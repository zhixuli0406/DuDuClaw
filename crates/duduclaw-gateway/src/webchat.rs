//! WebChat — embedded chat endpoint in the Dashboard.
//!
//! Provides a WebSocket endpoint `/ws/chat` for real-time conversation
//! directly from the web browser, without requiring any external messaging app.

use std::collections::HashSet;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use axum::{
    extract::ws::{Message, WebSocket, WebSocketUpgrade},
    extract::{ConnectInfo, State},
    http::HeaderMap,
    response::IntoResponse,
};
use duduclaw_auth::{JwtConfig, UserDb};
use duduclaw_core::truncate_bytes;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::channel_reply::ReplyContext;

/// Bound the member-key new-conversation exemptions retained by one socket.
const MAX_SOCKET_NEW_SESSIONS: usize = 256;

mod connection_limits;
pub use connection_limits::WebChatConnectionLimits;
pub(crate) use connection_limits::{
    WEBCHAT_GLOBAL_LIMIT_CODE, WEBCHAT_HANDSHAKE_BUSY_CODE, WEBCHAT_USER_LIMIT_CODE,
};
#[cfg(test)]
pub(crate) use connection_limits::{
    DEFAULT_MAX_CONNECTIONS_PER_USER, DEFAULT_MAX_TOTAL_WEBCHAT_CONNECTIONS,
    WEBCHAT_HANDSHAKE_BUSY_CLOSE_CODE, WEBCHAT_LIMIT_CLOSE_CODE,
    test_env::ClearWebChatLimitEnvGuard,
};

/// Closed set of host-issued conversation card kinds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardKind {
    Approval,
    Task,
    OwnerAsk,
}

/// Reference metadata only. Readers must fetch content through an authorized RPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardRef {
    pub kind: CardKind,
    pub id: String,
    pub at: chrono::DateTime<chrono::Utc>,
}

/// WebSocket message envelope.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ChatMessage {
    /// Host-issued navigation context for the originating internal conversation.
    #[serde(rename = "computer_watch")]
    ComputerWatch { agent_id: String, href: String, conv: Option<String> },
    /// Client → Server: first frame, authenticates the connection (C5).
    #[serde(rename = "auth")]
    Auth { #[serde(default)] token: Option<String>, #[serde(default)] member_key: Option<String> },
    /// Client → Server: cancel one owned pending turn.
    #[serde(rename = "cancel")]
    Cancel {
        #[serde(default)]
        request_id: Option<String>,
        session_id: Option<String>,
        conv: Option<String>,
        msg_id: Option<String>,
    },
    /// Client → Server: consume an owned offer to stop downstream work.
    #[serde(rename = "cancel_downstream")]
    CancelDownstream { downstream_ref: String, #[serde(default)] request_id: Option<String> },
    #[serde(rename = "logout")]
    Logout,
    #[serde(rename = "subscribe")]
    Subscribe { session_id: Option<String>, conv: Option<String> },
    /// Client → Server: user sends a message, optionally with file attachments.
    #[serde(rename = "user_message")]
    UserMessage {
        content: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context: Option<String>,
        session_id: Option<String>,
        /// L1 (per-agent routing): which AI staff member should answer. When
        /// present and the id resolves to a loaded agent, the reply runs against
        /// that agent's directory / SOUL / session (a per-agent session suffix
        /// keeps each employee's context isolated). When absent, behaviour is
        /// byte-compatible with the pre-L1 default-agent path. An id that does
        /// not resolve produces an `error` frame (fail-closed, no silent
        /// fall-through to the wrong agent).
        #[serde(default)]
        agent: Option<String>,
        /// Uploaded files (base64). Saved to disk and referenced by path in the
        /// prompt, mirroring the channel attachment pipeline (Telegram/LINE).
        #[serde(default, deserialize_with = "uploads::deserialize_attachments")]
        attachments: Vec<ChatAttachment>,
        /// Client conversation nonce (dashboard "conversation" id). Two roles:
        /// ① scopes this turn to its own server-side session bucket
        /// (`…#conv:<nonce>`), so an in-flight reply from conversation A persists
        /// to A's history and never bleeds into a freshly-opened conversation B;
        /// ② echoed back verbatim on every reply frame so the browser renders the
        /// reply into the conversation that started it — not whichever
        /// conversation happens to be open when a long task finishes. Absent →
        /// byte-compatible single-bucket behaviour (pre-fix clients).
        #[serde(default)]
        conv: Option<String>,
        /// Client id of this message (one per send; 1–64 of `[A-Za-z0-9_-]`,
        /// anything else is ignored). A `/交辦` derives its task id from it,
        /// so the same frame sent twice creates one task.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        msg_id: Option<String>,
    },
    /// Server → Client: temporary answer text. `assistant_done` replaces it
    /// with the authoritative answer; an error or stream reset discards it.
    /// Optional metadata keeps content-only clients wire-compatible.
    #[serde(rename = "assistant_chunk")]
    AssistantChunk {
        content: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        conv: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seq: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        block: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        epoch: Option<u64>,
    },
    /// Discard streamed text, including when failure or deliberate silence
    /// means no `assistant_done` follows. Never a persisted conversation row.
    #[serde(rename = "assistant_stream_reset")]
    AssistantStreamReset {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        conv: Option<String>,
        reason: String,
    },
    /// Server → Client: interim progress while a long task runs (tool
    /// activity / TODO task board). Purely informational; superseded by
    /// `assistant_done`.
    #[serde(rename = "progress")]
    Progress {
        content: String,
        /// "tool" | "todo" | "keepalive" — lets the dashboard build a live
        /// "agentic task insights" timeline instead of just a status string.
        #[serde(skip_serializing_if = "Option::is_none")]
        kind: Option<String>,
        /// Tool name for `kind == "tool"` (e.g. "Read", "Bash", "Grep").
        #[serde(skip_serializing_if = "Option::is_none")]
        tool: Option<String>,
        /// File path / search pattern extracted from the tool input, if any.
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        /// Conversation nonce this progress belongs to (echoed from the
        /// originating `user_message`). The browser drops frames whose `conv`
        /// differs from the conversation currently open — see `UserMessage.conv`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        conv: Option<String>,
    },
    /// Server → Client: a tool-step boundary in the agent's live task tree
    /// (openhuman-parity project C-P1). Emitted per `tool_use` block (start)
    /// and its matching `tool_result` (end), parsed from the Claude CLI
    /// stream-json. Purely additive to the text stream — older clients that
    /// don't recognise `type: "step"` MUST ignore it (they already ignore
    /// unknown frame types). The frontend (C-P2) folds these into a
    /// collapsible "Agentic task insights" tree.
    ///
    /// Wire shape (stable):
    /// ```json
    /// {"type":"step","phase":"start","tool":"Read","summary":"/etc/hosts","depth":0,"ts":1720598400123}
    /// {"type":"step","phase":"start","tool":"Bash","summary":"cargo test","depth":1,"ts":1720598400456}
    /// {"type":"step","phase":"end","tool":"Bash","depth":0,"ts":1720598400900}
    /// ```
    /// - `phase`: `"start"` | `"end"`.
    /// - `tool`: tool name (e.g. `Read` / `Bash` / `Grep` / `Task`).
    /// - `summary`: CJK-safe args summary, ≤120 chars; omitted on `end` and
    ///   when the tool has no summarisable input.
    /// - `depth`: nesting level — count of still-open tool calls when this step
    ///   started (a `Task` sub-agent's inner tools surface at `depth ≥ 1`).
    /// - `ts`: unix epoch milliseconds.
    #[serde(rename = "step")]
    Step {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seq: Option<u64>,
        phase: String,
        tool: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
        depth: usize,
        ts: u64,
        /// Conversation nonce this step belongs to (echoed from the originating
        /// `user_message`) — see `UserMessage.conv`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        conv: Option<String>,
    },
    /// Server → Client: the employee is thinking (see `crate::thinking`).
    /// Purely additive — older clients ignore unknown frame types. Never
    /// sent to a public-widget visitor. `text` / `line` are already masked
    /// and truncated, and only present when the viewer may see a summary.
    ///
    /// ```json
    /// {"type":"thinking","phase":"update","block":"t0","kind":"summary",
    ///  "text":"…","line":"正在比對兩份報表…","started_at":1729500000123,
    ///  "tokens":1240,"truncated":false,"conv":"c1"}
    /// ```
    /// - `phase`: `start` | `update` | `end`; `block`: `t0`, `t1`, … or `turn`
    ///   (whole-turn token usage).
    /// - `kind`: `summary` | `raw` | `progress` | `redacted` | `omitted`.
    /// - `duration_ms` on `end` only; `raw_needs_redaction` when raw
    ///   reasoning was withheld because redaction is off.
    /// - A `redacted` frame for a block that already showed text means the
    ///   outbound checks refused it: the client must drop the text it shows
    ///   for that block (later blocks of the turn arrive as `redacted` too).
    #[serde(rename = "thinking")]
    Thinking {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seq: Option<u64>,
        phase: String,
        block: String,
        kind: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        line: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        started_at: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        tokens: Option<u64>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        truncated: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        raw_needs_redaction: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        conv: Option<String>,
    },
    /// Server → Client: gated between-tool explanation. Dashboard-only.
    #[serde(rename = "narration")]
    Narration {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seq: Option<u64>,
        id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        withheld: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        truncated: bool,
        ts: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        conv: Option<String>,
    },
    /// Server → Client: a host-issued card for the originating conversation.
    #[serde(rename = "card")]
    Card { conv: String, card: CardRef },
    /// Server → Client: assistant finished responding.
    #[serde(rename = "assistant_done")]
    AssistantDone {
        /// Viewer-filtered timeline reconciliation, recorded before progress queue loss.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        process: Option<serde_json::Value>,
        content: String,
        tokens_used: u32,
        /// Conversation nonce this reply belongs to (echoed from the originating
        /// `user_message`). The browser renders it into that conversation only —
        /// see `UserMessage.conv`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        conv: Option<String>,
        /// The model that ACTUALLY produced this reply (parsed from the CLI
        /// stream-json `message.model`) — may differ from `session_info.model`
        /// (the configured intent) after CLI-side substitution. Absent when
        /// the backend didn't report one (chat commands, local inference).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// O-4→O-3: a structured chat-artifact (see
        /// `web/src/components/console/artifact-types.ts`'s `ChatArtifact`)
        /// derived from an O-4 `<system_operator_pending>` marker on this
        /// reply — e.g. a `confirm_action` card for a pending restart/
        /// shutdown/factory-reset. `None` for the overwhelming majority of
        /// replies (anything that never went through O-4's pending-op path).
        /// The raw marker tag is ALWAYS stripped from `content` before this
        /// frame is built, regardless of whether this field is populated —
        /// see `channel_reply::build_guarded_reply_with_session`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        artifact: Option<serde_json::Value>,
        /// The employee that answered (id). May differ from the selected
        /// employee when the message called someone else by `@`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
        /// That employee's display name, for the reply label.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_name: Option<String>,
        /// Knowledge-base sources the reply cites (`[n]` in `content`):
        /// `{n, chunk_id, source_id, title, locator, excerpt}`. The browser
        /// opens a passage through `knowledge.passage.get`, which re-checks
        /// permissions. Absent when nothing was cited.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        citations: Option<Vec<duduclaw_knowledge::cite::CitationRef>>,
        /// What this turn's `thinking` frames amounted to (tokens, number of
        /// blocks, final kinds; never text). Absent when no `thinking` frame
        /// was sent this turn — always for a public-widget visitor.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thinking: Option<crate::thinking::DoneMeta>,
        /// A task this reply created (`/交辦`): `{ "id", "agent" }`, so the
        /// dashboard can show a card that links to it. Absent otherwise.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<serde_json::Value>,
        /// All references issued this turn, including cards already decided.
        /// No card content or state is carried on this wire surface.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cards: Option<Vec<CardRef>>,
    },
    /// Server → Client: error occurred.
    #[serde(rename = "error")]
    Error {
        message: String,
        /// C-ACL (P0-S1): machine-readable error class for clients that need
        /// to branch without parsing zh-TW prose (e.g. an agent picker
        /// greying out an agent whose binding was just revoked). Absent on
        /// every error frame that predates this field — byte-compatible with
        /// clients that only ever read `message`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<String>,
        /// `mention_choices` only: the `@name` texts the user can pick.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        choices: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_after_secs: Option<u64>,
    },
    /// Server → Client: session info (sent on connect).
    #[serde(rename = "session_info")]
    SessionInfo {
        session_id: String,
        agent_name: String,
        agent_icon: String,
        /// Whether the agent's model can interpret uploaded images. The dashboard
        /// uses this to label the upload control and warn before sending an image
        /// to a text-only model. Documents are readable regardless.
        supports_vision: bool,
        /// Effective model id; refreshed with the executed model after a turn.
        model: String,
        /// `true` when this frame is a server-initiated refresh after an
        /// agent-config change (not a connect/resume announcement). The client
        /// updates only the agent metadata (name / icon / vision / model) and
        /// leaves its session state untouched.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        refresh: bool,
        /// Present only for dashboard users whose conversation partner is server-resolved.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resolved_agent: Option<serde_json::Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assignment_error: Option<serde_json::Value>,
    },
}

impl ChatMessage {
    /// Build a plain-text error frame (`code: None`) — the wire shape every
    /// error predating C-ACL used, so existing string-matching clients (e.g.
    /// the dashboard's `isResumeNotFound`) keep working unchanged.
    fn error(message: impl Into<String>) -> Self {
        ChatMessage::Error {
            message: message.into(),
            code: None,
            choices: None,
            reason: None,
            retry_after_secs: None,
        }
    }

    /// Build an error frame carrying a machine-readable `code` (ASCII
    /// snake_case) so a client can branch on error class without parsing
    /// zh-TW prose.
    fn error_coded(message: impl Into<String>, code: &'static str) -> Self {
        ChatMessage::Error {
            message: message.into(),
            code: Some(code.to_string()),
            choices: None,
            reason: None,
            retry_after_secs: None,
        }
    }

    /// An error frame with a code and the `@name` choices to offer.
    fn error_choices(message: impl Into<String>, code: &'static str, choices: Vec<String>) -> Self {
        ChatMessage::Error {
            message: message.into(),
            code: Some(code.to_string()),
            choices: Some(choices),
            reason: None,
            retry_after_secs: None,
        }
    }
}

const MAX_WEBCHAT_CONTEXT_BYTES: usize = 4_096;
const MAX_WEBCHAT_CONTEXT_CHARS: usize = 2_000;

fn validate_client_context(context: Option<String>) -> std::result::Result<Option<String>, (&'static str, usize)> {
    let Some(context) = context else { return Ok(None); };
    let bytes = context.len();
    if bytes > MAX_WEBCHAT_CONTEXT_BYTES || context.chars().nth(MAX_WEBCHAT_CONTEXT_CHARS).is_some() {
        return Err(("length_limit", bytes));
    }
    if context.contains('\0') {
        return Err(("nul_byte", bytes));
    }
    Ok((!context.trim().is_empty()).then_some(context))
}

#[cfg(test)]
mod context_validation_tests {
    use super::*;

    #[test]
    fn context_bounds_apply_before_normalization() {
        let exact_bytes = "\u{10000}".repeat(1_024);
        assert_eq!(validate_client_context(Some(exact_bytes.clone())), Ok(Some(exact_bytes)));
        let exact_chars = "x".repeat(MAX_WEBCHAT_CONTEXT_CHARS);
        assert_eq!(validate_client_context(Some(exact_chars.clone())), Ok(Some(exact_chars)));
        assert_eq!(validate_client_context(None), Ok(None));
        assert_eq!(validate_client_context(Some(" \t ".into())), Ok(None));
        assert_eq!(validate_client_context(Some(" hi  ".into())), Ok(Some(" hi  ".into())));
        assert_eq!(validate_client_context(Some("  \0 ".into())), Err(("nul_byte", 4)));
        assert_eq!(validate_client_context(Some(" ".repeat(MAX_WEBCHAT_CONTEXT_BYTES + 1))),
            Err(("length_limit", MAX_WEBCHAT_CONTEXT_BYTES + 1)));
        assert_eq!(validate_client_context(Some("x".repeat(MAX_WEBCHAT_CONTEXT_CHARS + 1))),
            Err(("length_limit", MAX_WEBCHAT_CONTEXT_CHARS + 1)));
    }
}

pub(crate) mod ag_ui;
mod liveness;
mod turns;
pub(crate) use turns::timeline;
#[cfg(test)]
pub(crate) use turns::entry_gate_all_helpers;

pub(crate) use turns::configured_global_limit;

pub(crate) fn current_turn_id() -> Option<String> {
    turns::TURN_ID.try_with(Clone::clone).ok()
}

fn subscription_unavailable(sid: &str, conv: Option<&str>) -> Message {
    // Echo only the requested correlation, never a session lookup result.
    Message::Text(serde_json::json!({"type":"error", "code":"subscription_unavailable",
        "message":"目前無法接續這段對話，請稍後再試。", "session_id":sid, "conv":conv}).to_string().into())
}

/// Sent instead of a reply when a turn produced none (B10).
const NO_REPLY_TEXT: &str = "這則訊息沒有產生回覆，請稍後再傳一次。";
/// Machine code of [`NO_REPLY_TEXT`] for clients that word it themselves.
const NO_REPLY_CODE: &str = "no_reply";
mod route;
mod entry;
mod uploads;
pub(crate) mod access;

/// A file attachment uploaded through the WebChat socket.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatAttachment {
    /// Original file name (sanitized server-side before writing to disk).
    pub filename: String,
    /// MIME type hinted by the browser; falls back to magic-byte detection.
    #[serde(default)]
    pub mime: Option<String>,
    /// Base64-encoded file bytes (standard alphabet).
    pub data_base64: String,
}

/// C-ACL (P0-S1, 2026-08 audit): TTL for the per-user ACL snapshot cache
/// (`WebChatState::acl_cache`) that gates explicit `agent` selection in a
/// `user_message`. Short enough that revoking a user's binding
/// (`users.unbind_agent`) takes effect for WebChat within this window instead
/// of riding out a JWT's full lifetime (JWT `access_levels` are baked in at
/// issue time and never re-checked) — a bounded staleness window instead of
/// an active-connection disconnect mechanism.
const ACL_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(60);

/// Snapshot of what a user may call — role, direct bindings and team
/// grants (`duduclaw_auth::EffectiveAccess`, read live from users.db at one
/// ACL generation) — the data `WebChatState::agent_access_allowed` needs to
/// gate explicit `agent` selection in a WebChat `user_message`. The edition
/// lease captures the epoch used to filter team grants. There is no DB handle,
/// so the decision logic below (`acl_allows_agent` /
/// `resolve_agent_acl`) is unit-testable without a live `UserDb`.
#[derive(Debug, Clone)]
struct AclSnapshot {
    edition: crate::team_edition::EditionSnapshot,
    access: std::sync::Arc<duduclaw_auth::EffectiveAccess>,
}

impl AclSnapshot {
    fn role(&self) -> duduclaw_auth::UserRole {
        self.access.role
    }

    fn generation(&self) -> u64 {
        self.access.generation
    }
}

/// C-ACL (P0-S1): may `snapshot`'s user address `agent_name` by name in a
/// `user_message`? Admins pass unconditionally; everyone else needs a
/// binding to the named agent at ANY access level — Viewer is enough to
/// converse — or a team grant (a Manager calling an employee bound to one of
/// their reports). This gates *which agent* the turn addresses, not what the
/// user may do to it once selected; that finer-grained check is
/// `duduclaw_auth::acl::require_agent_access` on the dashboard RPC path, and
/// team grants never reach it.
fn acl_allows_agent(snapshot: &AclSnapshot, agent_name: &str) -> bool {
    snapshot.role() == duduclaw_auth::UserRole::Admin || snapshot.access.may_call(agent_name)
}

/// Compose a (possibly failed) ACL lookup into a final allow/deny decision.
/// Fails CLOSED: any lookup error (DB unavailable, corrupt row, the user
/// record vanished mid-session) denies rather than falling through to
/// "allow".
fn resolve_agent_acl(snapshot: &Result<AclSnapshot, String>, agent_name: &str) -> bool {
    match snapshot {
        Ok(s) => acl_allows_agent(s, agent_name),
        Err(_) => false,
    }
}

/// Additional legacy resume check. Dashboard non-admins always pass through
/// `authorize_target` first, including the default/main session branch.
fn resume_needs_acl_check(stored_agent: &str, default_agent: &str) -> bool {
    stored_agent != default_agent
}

/// Principal prefix of a public-widget visitor (set by the widget-key login).
pub(crate) const WIDGET_VISITOR_PREFIX: &str = "widget-visitor:";

/// Is this WebChat principal a public-widget visitor (not a dashboard
/// account)? Anchored prefix on the server-minted principal.
pub(crate) fn is_widget_visitor(auth_user: &str) -> bool {
    auth_user.starts_with(WIDGET_VISITOR_PREFIX)
}

/// The `thinking` frame for one gated event, or `None` for a public-widget
/// visitor (they never see that the employee is thinking, not even timing).
pub(crate) fn thinking_frame(
    ev: crate::thinking::ThinkingEvent,
    conv: Option<String>,
    widget_visitor: bool,
) -> Option<ChatMessage> {
    if widget_visitor {
        return None;
    }
    Some(ChatMessage::Thinking {
        seq: None,
        phase: ev.phase.as_str().to_string(),
        block: ev.block_id,
        kind: ev.kind.as_str().to_string(),
        text: ev.text,
        line: ev.line,
        started_at: ev.started_at,
        duration_ms: ev.duration_ms,
        tokens: ev.tokens,
        truncated: ev.truncated,
        raw_needs_redaction: ev.raw_needs_redaction,
        conv,
    })
}

/// Like thinking, narration is never sent to public-widget visitors.
pub(crate) fn narration_frame(
    ev: crate::channel_reply::NarrationEvent,
    seq: Option<u64>,
    conv: Option<String>,
    widget_visitor: bool,
) -> Option<ChatMessage> {
    if widget_visitor { return None; }
    Some(ChatMessage::Narration {
        seq, id: ev.id, text: if ev.withheld { None } else { ev.text },
        withheld: ev.withheld, truncated: ev.truncated, ts: ev.ts_ms, conv,
    })
}

/// Whether a WebChat caller may run admin-gated chat commands. Mirrors the
/// other channels' `admin_users` gate (an explicit admin list, no manager
/// tier): only an **active dashboard account with the Admin role**. A
/// public-widget visitor (`widget-visitor:…`) is never an admin, and any
/// lookup failure denies (fail closed).
fn webchat_command_admin(user_db: &UserDb, auth_user: &str) -> bool {
    if is_widget_visitor(auth_user) {
        return false;
    }
    matches!(
        user_db.get_user(auth_user),
        Ok(Some(u)) if u.status == duduclaw_auth::UserStatus::Active
            && u.role == duduclaw_auth::UserRole::Admin
    )
}

/// Load what `user_id` may call from the auth DB — the DB round-trip
/// `WebChatState::agent_access_allowed` performs on a cache miss.
/// `generation` is the ACL generation read before this call; an inactive
/// account's empty snapshot is stamped with it.
fn load_acl_snapshot(
    home: &std::path::Path,
    user_db: &UserDb,
    user_id: &str,
    generation: Option<u64>,
) -> Result<AclSnapshot, String> {
    // An unknown account fails closed; an inactive one keeps no bindings and
    // is never Admin (the JWT may outlive a suspension).
    if user_db.get_user(user_id)?.is_none() {
        return Err("user not found".to_string());
    }
    let (access, edition) = crate::trigger_route::access::load_account_with_edition(home, user_db, user_id)?;
    match access {
        Some(access) => Ok(AclSnapshot { access, edition }),
        None => Ok(AclSnapshot {
            edition,
            access: crate::trigger_route::access::inactive_access(
                user_id,
                generation.unwrap_or(0),
            ),
        }),
    }
}

/// Shared state for WebChat connections.
pub struct WebChatState {
    pub ctx: Arc<ReplyContext>,
    /// C5: JWT verifier — the WebChat socket now authenticates like /ws.
    jwt_config: Arc<JwtConfig>,
    /// C5: user store — confirms the authenticated user is still active.
    user_db: Arc<UserDb>,
    live_ctx_cache: Arc<crate::handlers::live_context::LiveContextCache>,
    #[cfg(test)]
    credential_results: std::sync::Mutex<std::collections::VecDeque<crate::handlers::live_context::SocketValidity>>,
    /// Track active connections per user_id.
    turns: Arc<turns::Registry>,
    subscriptions: turns::Subscriptions,
    approvals: Option<crate::approval::ApprovalBroker>,
    connection_limits: WebChatConnectionLimits,
    global_semaphore: Arc<tokio::sync::Semaphore>,
    limit_warn_throttles: std::sync::Mutex<connection_limits::LimitWarnThrottles>,
    connections: tokio::sync::Mutex<std::collections::HashMap<String, usize>>,
    /// C-ACL (P0-S1): per-user callable-set snapshot cache, keyed by
    /// authenticated user id. Populated lazily; an entry is reused only at
    /// the ACL generation it was read at, and for `ACL_CACHE_TTL` at most.
    acl_cache:
        tokio::sync::Mutex<std::collections::HashMap<String, (AclSnapshot, std::time::Instant)>>,
}

/// Transport-only provenance, never deserialized from a client or serialized.
#[derive(Clone)]
pub(crate) enum ChatCredential {
    Jwt(duduclaw_auth::jwt::Claims),
    Member(duduclaw_auth::UserContext),
}
tokio::task_local! {
    /// Host-set credential provenance; explicitly carried across turn tasks.
    pub(crate) static MAIN_CREDENTIAL_ORIGIN: duduclaw_auth::acl::ContextOrigin;
}

pub(crate) fn main_credential_origin() -> duduclaw_auth::acl::ContextOrigin {
    MAIN_CREDENTIAL_ORIGIN.try_with(|origin| *origin)
        .unwrap_or(duduclaw_auth::acl::ContextOrigin::Other)
}

impl ChatCredential {
    pub(crate) fn origin(&self) -> duduclaw_auth::acl::ContextOrigin {
        match self {
            Self::Jwt(_) => duduclaw_auth::acl::ContextOrigin::DashboardSession,
            Self::Member(_) => duduclaw_auth::acl::ContextOrigin::MemberKey,
        }
    }
    fn user_id(&self) -> &str {
        match self { Self::Jwt(claims) => &claims.sub, Self::Member(ctx) => &ctx.user_id }
    }
    fn valid_at_delivery(&self, home: &std::path::Path, db: &UserDb, now: u64) -> bool {
        match self {
            Self::Jwt(claims) => webchat_credential_expiry(home, claims)
                .is_ok_and(|expiry| expiry.is_none_or(|expiry| now < expiry)),
            Self::Member(ctx) => crate::member_keys::refresh(home, db, ctx).is_ok(),
        }
    }
}
impl From<duduclaw_auth::jwt::Claims> for ChatCredential {
    fn from(claims: duduclaw_auth::jwt::Claims) -> Self { Self::Jwt(claims) }
}

impl WebChatState {
    pub fn new(ctx: Arc<ReplyContext>, jwt_config: Arc<JwtConfig>, user_db: Arc<UserDb>) -> Self {
        let connection_limits = WebChatConnectionLimits::load_from_home(&ctx.home_dir);
        Self::with_connection_limits(ctx, jwt_config, user_db, connection_limits)
    }

    pub fn with_connection_limits(
        ctx: Arc<ReplyContext>,
        jwt_config: Arc<JwtConfig>,
        user_db: Arc<UserDb>,
        connection_limits: WebChatConnectionLimits,
    ) -> Self {
        let connection_limits = connection_limits.normalized();
        let approvals = crate::approval::ApprovalBroker::open(&ctx.home_dir).map_err(|error| {
            warn!(%error, "WebChat approval store unavailable");
        }).ok();
        Self {
            ctx,
            jwt_config,
            user_db,
            live_ctx_cache: Arc::new(Default::default()),
            #[cfg(test)]
            credential_results: Default::default(),
            turns: Arc::new(turns::Registry::default()),
            subscriptions: Default::default(),
            approvals,
            global_semaphore: Arc::new(tokio::sync::Semaphore::new(
                connection_limits.max_total_connections,
            )),
            connection_limits,
            limit_warn_throttles: std::sync::Mutex::new(connection_limits::LimitWarnThrottles::new(
                connection_limits::LIMIT_WARN_INTERVAL,
            )),
            connections: tokio::sync::Mutex::new(std::collections::HashMap::new()),
            acl_cache: tokio::sync::Mutex::new(std::collections::HashMap::new()),
        }
    }

    pub fn connection_limits(&self) -> WebChatConnectionLimits {
        self.connection_limits
    }

    #[cfg(test)]
    pub(crate) fn available_global_connection_permits(&self) -> usize {
        self.global_semaphore.available_permits()
    }

    pub(crate) fn active_global_connections(&self) -> usize {
        self.connection_limits
            .max_total_connections
            .saturating_sub(self.global_semaphore.available_permits())
    }

    async fn log_global_limit_if_allowed(&self) {
        let decision = self
            .limit_warn_throttles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .global
            .check_at(std::time::Instant::now());
        if !decision.emit {
            return;
        }
        let top = {
            let map = self.connections.lock().await;
            connection_limits::top_occupants(&map, connection_limits::TOP_OCCUPANTS_LIMIT)
        };
        let top_occupants = connection_limits::format_top_occupants(&top);
        warn!(
            active_connections = self.active_global_connections(),
            max_total_connections = self.connection_limits.max_total_connections,
            suppressed = decision.suppressed,
            top_occupants = %top_occupants,
            "WebChat global connection limit reached"
        );
    }

    fn log_pre_auth_limit_if_allowed(&self, rate_limit_id: &str) {
        let decision = self
            .limit_warn_throttles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pre_auth_ip
            .check_at(std::time::Instant::now());
        if !decision.emit {
            return;
        }
        warn!(
            occupant = %connection_limits::anonymize_occupant_key(rate_limit_id),
            max_connections_per_user = self.connection_limits.max_connections_per_user,
            suppressed = decision.suppressed,
            "WebChat pre-auth per-IP handshake limit reached"
        );
    }

    fn log_user_limit_if_allowed(&self, authenticated_key: &str) {
        let decision = self
            .limit_warn_throttles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .per_user
            .check_at(std::time::Instant::now());
        if !decision.emit {
            return;
        }
        warn!(
            occupant = %connection_limits::anonymize_occupant_key(authenticated_key),
            max_connections_per_user = self.connection_limits.max_connections_per_user,
            suppressed = decision.suppressed,
            "WebChat per-user connection limit reached"
        );
    }

    /// Verify a JWT and confirm the user is active. Returns the user id.
    /// Returns `(auth_user, must_change_password)`. The bool rides along
    /// exactly like `UserContext::must_change_password` on the dashboard WS
    /// path (`server.rs::jwt_account_gate`) — the handshake succeeds for
    /// any Active account, flagged or not; the caller (the socket loop)
    /// restricts a flagged connection to a guidance-only reply instead of
    /// refusing to connect at all. A widget-mode visitor never carries this
    /// flag (there is no account to force a password change on).
    fn authenticate(&self, token: &str) -> Result<(String, bool), String> {
        // WP1.3/1.8 (ecosystem): public-widget visitor mode — site-embedded
        // chat for anonymous visitors (WordPress widget, website demo).
        // Default OFF; every failure path denies. JWT path is untouched.
        if let Some(presented) = token.strip_prefix("widget:") {
            return widget_authenticate(&self.ctx.home_dir, presented).map(|id| (id, false));
        }
        authenticate_with(&self.jwt_config, &self.user_db, token)
    }

    // Existing conversations require a live opt-in; new turns do not use this gate.
    async fn member_conversation_allowed(&self, credential: Option<&ChatCredential>) -> bool {
        let Some(ChatCredential::Member(ctx)) = credential else { return true; };
        let home = self.ctx.home_dir.clone();
        let db = self.user_db.clone();
        let ctx = ctx.clone();
        matches!(tokio::task::spawn_blocking(move || {
            crate::member_keys::refresh_authority(&home, &db, &ctx)
                .map(|live| live.include_conversations)
        }).await, Ok(Ok(true)))
    }

    async fn chat_credential_validity(&self, credential: Option<&ChatCredential>, heartbeat: bool) -> crate::handlers::live_context::SocketValidity {
        use crate::handlers::live_context::SocketValidity;
        match credential {
            Some(ChatCredential::Member(ctx)) => {
                let home = self.ctx.home_dir.clone();
                let db = self.user_db.clone();
                let ctx = ctx.clone();
                match tokio::task::spawn_blocking(move || crate::member_keys::refresh(&home, &db, &ctx)).await {
                    Ok(Ok(_)) => SocketValidity::Valid,
                    // A key connection closes on any unreadable authority.
                    _ => SocketValidity::Revoked,
                }
            }
            Some(ChatCredential::Jwt(claims)) => self.credential_validity(Some(claims), heartbeat).await,
            None => self.credential_validity(None, heartbeat).await,
        }
    }

    async fn credential_validity(&self, claims: Option<&duduclaw_auth::jwt::Claims>, heartbeat: bool) -> crate::handlers::live_context::SocketValidity {
        use crate::handlers::live_context::SocketValidity;
        #[cfg(test)]
        if let Some(result) = self.credential_results.lock().unwrap().pop_front() {
            return result;
        }
        let Some(claims) = claims else { return SocketValidity::Valid; }; // Public widget.
        let Ok(ctx) = duduclaw_auth::UserContext::from_claims(claims, false) else { return SocketValidity::Revoked; };
        let db = self.user_db.clone();
        let cache = self.live_ctx_cache.clone();
        let live = tokio::task::spawn_blocking(move ||
            crate::handlers::live_context::resolve_socket_context(&db, &cache, &ctx, heartbeat)).await;
        match live {
            Ok(Ok(live)) => if webchat_credential_valid(&self.ctx.home_dir, &self.user_db, claims, &live, chrono::Utc::now().timestamp().max(0) as u64) {
                SocketValidity::Valid
            } else { SocketValidity::Revoked },
            Ok(Err(e)) => SocketValidity::from_error(&e),
            Err(_) => SocketValidity::Unavailable,
        }
    }

    /// C-ACL (P0-S1): may `user_id` address `agent_name` by name in a
    /// `user_message`? Reads the short-TTL `acl_cache` first so a chatty
    /// conversation doesn't hit sqlite on every turn; a miss (or expiry)
    /// re-queries `UserDb` directly and refreshes the cache entry on success.
    /// A failed lookup is logged and denies (fail-closed) without touching
    /// the cache — a transient DB hiccup should not poison a good decision
    /// for `ACL_CACHE_TTL`, and should not cache a bad one either.
    async fn agent_access_allowed(&self, user_id: &str, agent_name: &str) -> bool {
        let lookup = self.acl_snapshot(user_id).await;
        if let Err(e) = &lookup {
            warn!(user_id, agent = %agent_name, "WebChat ACL lookup failed — denying agent selection: {e}");
        }
        if is_widget_visitor(user_id) { return false; }
        let Ok(snapshot) = &lookup else { return false; };
        if matches!(&lookup, Ok(s) if s.role() == duduclaw_auth::UserRole::Admin)
            && main_credential_origin() != duduclaw_auth::acl::ContextOrigin::MemberKey {
            return true;
        }
        // This helper checks named grants or effective main-list admission;
        // execution/resume checks operational status separately.
        let sender = crate::trigger_route::SenderAccess::from_effective(snapshot.access.clone())
            .with_credential_origin(crate::webchat::main_credential_origin())
            .for_webchat_converse(&self.ctx.home_dir).await;
        self.ctx.registry.read().await.get(agent_name)
            .is_some_and(|agent| sender.webchat_allows(agent)
                && (resolve_agent_acl(&lookup, agent_name) || sender.main_converse_allowed(agent)))
    }

    async fn acquire_connection(&self, user_id: &str) -> bool {
        let mut map = self.connections.lock().await;
        let count = map.entry(user_id.to_string()).or_insert(0);
        if *count >= self.connection_limits.max_connections_per_user {
            return false;
        }
        *count += 1;
        true
    }

    async fn release_connection(&self, user_id: &str) {
        let mut map = self.connections.lock().await;
        if let Some(count) = map.get_mut(user_id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                map.remove(user_id);
            }
        }
    }
}

/// WP1.3/1.8 (ecosystem): public-widget visitor auth. Gate requirements —
/// ALL must hold, every miss is a DENY (fail-closed):
///   1. `config.toml [webchat] public_widget = true` (explicit opt-in;
///      default off),
///   2. `widget_key` present with ≥16 chars,
///   3. the presented key matches (constant-time).
///
/// Threat model: the key ships inside the public page's JS, so it is public
/// by design — it grants exactly one thing: anonymous visitor chat, behind
/// the existing per-IP connection cap and the global WebChat semaphore. What
/// it must never grant is access to ANYONE ELSE's conversation: each
/// connection gets a unique random visitor identity, so the resume-ownership
/// guard (keyed on this identity) can never match another visitor's session.
fn widget_authenticate(home_dir: &std::path::Path, presented: &str) -> Result<String, String> {
    let raw = std::fs::read_to_string(home_dir.join("config.toml"))
        .map_err(|_| "widget mode not configured".to_string())?;
    let cfg: toml::Value = raw
        .parse()
        .map_err(|_| "widget mode not configured".to_string())?;
    let section = cfg.get("webchat").ok_or("widget mode not configured")?;
    if section.get("public_widget").and_then(|v| v.as_bool()) != Some(true) {
        return Err("widget mode disabled".to_string());
    }
    let key = section
        .get("widget_key")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if key.len() < 16 {
        return Err("widget key missing or too short (min 16 chars)".to_string());
    }
    if !crate::auth::constant_time_eq(key.as_bytes(), presented.as_bytes()) {
        return Err("invalid widget key".to_string());
    }
    Ok(format!("{WIDGET_VISITOR_PREFIX}{}", uuid::Uuid::new_v4()))
}

/// Credential quotas use the authenticated account, never the socket suffix.
/// Widget identities deliberately rotate for session isolation, so all widget
/// visitors share a bucket and never become durable user holders.
pub(crate) fn credential_principal(auth_user: &str) -> String {
    if is_widget_visitor(auth_user) || auth_user.is_empty() {
        return "webchat-anonymous".into();
    }
    use sha2::{Digest, Sha256};
    format!("webchat-user:{}", hex::encode(Sha256::digest(auth_user.as_bytes())))
}

/// Stable, id-safe owner tag for an authenticated user.
///
/// A raw user id cannot go into a session id directly: ids are `:`-delimited
/// and the session id is surfaced to the dashboard, so embedding the account
/// identifier would both break parsing and leak who owns a conversation. A
/// truncated SHA-256 is stable across connections (which is the whole point —
/// it survives page reloads), collision-resistant enough at 12 hex chars for
/// per-installation user counts, and reveals nothing.
pub fn webchat_owner_tag(auth_user: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(auth_user.as_bytes());
    hex::encode(digest)[..12].to_string()
}

/// Whether `want` is a webchat session this owner may resume.
///
/// Ownership is by AUTHENTICATED USER, not by connection: a session created in
/// one tab must stay resumable after a reload, from a second tab, or from the
/// sidebar's 對話紀錄. Fail-closed for everything else — a different user's tag,
/// a session from another channel (`telegram:` / `discord:` never carry this
/// prefix), or a crafted id that merely starts with the same characters (the
/// trailing separator makes `…{tag}evil:` fail).
///
/// Pure — exported for tests.
pub fn owns_webchat_session(want: &str, owner_tag: &str) -> bool {
    if owner_tag.is_empty() {
        return false;
    }
    let scope = format!("webchat:webchat:{owner_tag}:");
    want.starts_with(&scope)
}

/// C5: core WebChat authentication logic, decoupled from `WebChatState` so it
/// is unit-testable with just a `JwtConfig` + `UserDb` (no `ReplyContext`).
///
/// Verifies the JWT and confirms the named user is still a live, usable
/// account: the token must be valid, the user must exist, and be `Active`.
/// Production behavior is identical — `authenticate` delegates here.
///
/// Returns `(user_id, must_change_password)`. A caller flagged
/// `must_change_password` (the bootstrap `admin@local`, or any account an
/// operator has reset) is NOT refused here — the flag rides along instead,
/// mirroring `server.rs::jwt_account_gate`'s C1 fix on the dashboard WS
/// path. Before this, an `Err("password change required")` here closed the
/// socket outright; WebChat has no self-service change-password flow to
/// redirect a stuck visitor to (unlike the dashboard, which at least has an
/// account-settings screen behind the same gate), so that was a dead end,
/// not a recoverable failure. The socket loop reads this flag and restricts
/// the connection to a guidance-only reply for every `user_message` instead.
pub(crate) fn authenticate_with(
    jwt_config: &JwtConfig,
    user_db: &UserDb,
    token: &str,
) -> Result<(String, bool), String> {
    if duduclaw_auth::member_keys::is_member_key(token)
        || duduclaw_auth::status_tokens::is_status_token(token)
        || duduclaw_auth::api_refresh::is_api_refresh_token(token) { return Err("invalid token type".into()); }
    let claims = jwt_config
        .verify_access_token(token)
        .map_err(|e| format!("invalid token: {e}"))?;
    if !user_db.remember_session_valid_for_token(claims.jti.as_deref(), &claims.sub, Some(claims.iat), chrono::Utc::now().timestamp())? {
        return Err("登入裝置已登出，請重新登入。".into());
    }
    match user_db.get_user(&claims.sub) {
        Ok(Some(u)) if u.status == duduclaw_auth::UserStatus::Active && duduclaw_auth::mfa::credential_epoch_matches(claims.credential_epoch, u.credential_epoch) => {
            Ok((claims.sub, u.must_change_password))
        }
        Ok(Some(_)) => Err("account suspended".to_string()),
        Ok(None) => Err("user not found".to_string()),
        Err(_) => Err("auth service unavailable".to_string()),
    }
}

fn webchat_credential_valid(home: &std::path::Path, user_db: &UserDb, claims: &duduclaw_auth::jwt::Claims,
    live: &duduclaw_auth::UserContext, now: u64) -> bool {
    if !duduclaw_auth::remembered_sessions::socket_age_valid(now.saturating_sub(claims.iat))
        || !duduclaw_auth::mfa::credential_epoch_matches(claims.credential_epoch, live.credential_epoch)
        || !user_db.remember_session_valid_for_token(claims.jti.as_deref(), &claims.sub, Some(claims.iat), i64::try_from(now).unwrap_or(i64::MAX)).unwrap_or(false) { return false; }
    webchat_credential_expiry(home, claims).is_ok_and(|expiry| expiry.is_none_or(|expiry| now < expiry))
}

fn webchat_credential_expiry(home: &std::path::Path, claims: &duduclaw_auth::jwt::Claims) -> Result<Option<u64>, String> {
    let personal = !crate::team_edition::team_grants_enabled(home);
    crate::mfa::enforced(home, personal)
        .map(|required| {
            // The final writer also enforces the remembered-session socket age
            // limit when a frame waits in the output queue across the deadline.
            let socket_expiry = claims.iat.saturating_add(86400);
            Some(if required || (!personal && claims.credential_epoch > 0) {
                claims.exp.min(socket_expiry)
            } else { socket_expiry })
        })
}

/// Axum handler: upgrade HTTP to WebSocket for WebChat.
///
/// SEC2-M2: Derives `user_id` from the peer IP address so that the
/// per-user connection limit is effective rather than trivially bypassed
/// by reconnecting (each reconnect previously generated a fresh UUID).
pub async fn ws_chat_handler(
    ws: WebSocketUpgrade,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    State(state): State<Arc<WebChatState>>,
) -> impl IntoResponse {
    // C5 fix: reject cross-site WebSocket hijacking (CSWSH). Previously this
    // endpoint had no Origin check at all.
    if !crate::server::origin_is_allowed(&headers) {
        let origin = headers
            .get("origin")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        warn!(origin, "WebChat connection rejected: invalid origin");
        return axum::http::StatusCode::FORBIDDEN.into_response();
    }
    ws.max_message_size(uploads::MAX_MESSAGE_BYTES)
        .max_frame_size(uploads::MAX_MESSAGE_BYTES)
        .on_upgrade(move |socket| handle_chat_socket(socket, state, peer.ip()))
        .into_response()
}

/// Public entry point for WebChat socket handling (used by server.rs).
/// Caller must supply the peer IP so the per-user limit is correctly enforced.
pub async fn handle_chat_socket_public(
    socket: WebSocket,
    state: Arc<WebChatState>,
    peer_ip: IpAddr,
) {
    handle_chat_socket(socket, state, peer_ip).await;
}

/// Outbound staging happens after the model future's principal scope has
/// ended. Carry the authenticated socket principal across the actual archive
/// write too; model text and a declared path never establish ownership.
async fn stage_owned_webchat_deliverable(
    principal: &str,
    raw: &str,
    agent_dir: &std::path::Path,
    home: &std::path::Path,
    check: Option<&crate::office_docs::DeliveryCheck<'_>>,
    origin: crate::artifacts::ArtifactOrigin,
) -> Result<crate::office_docs::StagedDeliverable, String> {
    crate::ccr_runtime::AUTHENTICATED_WEBCHAT_PRINCIPAL
        .scope(
            principal.to_owned(),
            crate::office_docs::stage_deliverable_checked(
                raw,
                agent_dir,
                home,
                origin,
                Some("webchat"),
                check,
            ),
        )
        .await
}

/// These paths come only from `StagedDeliverable::owned_archive_path`, which
/// names fresh guarded copies. Never remove an attachment that existed before
/// this reply.
async fn rollback_owned_webchat_archives(paths: &[PathBuf]) {
    for path in paths {
        let Some(parent) = path.parent() else { continue; };
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue; };
        if let Ok(directory) = crate::fs_safe::SafeDir::open_nofollow(parent, false) {
            let _ = directory.remove_file(name);
        }
    }
}

async fn rollback_before_final_reply(validity: crate::handlers::live_context::SocketValidity,
    recovery: &mut crate::handlers::live_context::SocketRecovery, paths: &[PathBuf]) -> bool {
    if recovery.observe(validity, false) {
        return true;
    }
    rollback_owned_webchat_archives(paths).await;
    false
}

/// Process a WebChat WebSocket connection.
async fn handle_chat_socket(mut socket: WebSocket, state: Arc<WebChatState>, peer_ip: IpAddr) {
    let _permit = match Arc::clone(&state.global_semaphore).try_acquire_owned() {
        Ok(permit) => permit,
        Err(_) => {
            state.log_global_limit_if_allowed().await;
            let frame = connection_limits::limit_error_frame(
                WEBCHAT_GLOBAL_LIMIT_CODE,
                connection_limits::WEBCHAT_GLOBAL_LIMIT_MESSAGE,
            );
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), async {
                if let Ok(json) = serde_json::to_string(&frame) {
                    let _ = socket.send(Message::Text(json.into())).await;
                }
                let _ = socket
                    .send(connection_limits::limit_close_frame(WEBCHAT_GLOBAL_LIMIT_CODE))
                    .await;
            })
            .await;
            return;
        }
    };

    // Use IP for rate limiting (per-IP connection count). The session id itself
    // is keyed by the AUTHENTICATED user (below), not the IP — see
    // `webchat_owner_tag`.
    let rate_limit_id = format!("webchat:{peer_ip}");
    let session_uuid = uuid::Uuid::new_v4().to_string();
    let session_suffix = truncate_bytes(&session_uuid, 8);

    if !state.acquire_connection(&rate_limit_id).await {
        state.log_pre_auth_limit_if_allowed(&rate_limit_id);
        let frame = connection_limits::limit_error_frame(
            WEBCHAT_HANDSHAKE_BUSY_CODE,
            connection_limits::WEBCHAT_HANDSHAKE_BUSY_MESSAGE,
        );
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            if let Ok(json) = serde_json::to_string(&frame) {
                let _ = socket.send(Message::Text(json.into())).await;
            }
            let _ = socket
                .send(connection_limits::handshake_busy_close_frame())
                .await;
        })
        .await;
        return;
    }

    let socket_gate = turns::SocketGate::default();
    let (sink, mut stream) = turns::GuardedSocket::new(socket, socket_gate.clone()).split();
    let mut sink = turns::BoundedSocketSink(sink);

    // ── C5: in-band authentication gate ──────────────────────────────────
    // The first frame MUST be `{"type":"auth","token":"<jwt>"}`. Without a
    // valid token the connection is closed before any agent/LLM interaction.
    // Timeout-guarded to prevent Slowloris-style resource exhaustion.
    // `must_change_password` rides along here rather than being refused —
    // see `authenticate_with`'s doc comment. The connection still opens
    // normally; every `user_message` from a flagged account gets a
    // guidance-only reply instead of reaching the agent (checked below,
    // inside the message loop).
    let mut credential = None;
    let (auth_user, must_change_password) = {
        let auth_timeout = std::time::Duration::from_secs(10);
        let authed = match tokio::time::timeout(auth_timeout, stream.next()).await {
            Ok(Some(Ok(Message::Text(text)))) => match uploads::parse_message(&text) {
                Ok(ChatMessage::Auth { token: None, member_key: Some(raw) }) => {
                    crate::member_keys::authenticate(&state.ctx.home_dir, &state.user_db, &raw).map(|ctx| {
                        let identity = (ctx.user_id.clone(), false);
                        credential = Some(ChatCredential::Member(ctx));
                        identity
                    })
                },
                Ok(ChatMessage::Auth { token: Some(token), member_key: None }) => {
                    state.authenticate(&token).and_then(|identity| {
                        if !token.starts_with("widget:") {
                            credential = Some(ChatCredential::Jwt(state.jwt_config.verify_access_token(&token)?));
                        }
                        Ok(identity)
                    })
                },
                _ => Err("first frame must be an auth message".to_string()),
            },
            _ => Err("authentication handshake timed out or closed".to_string()),
        };
        match authed {
            Ok(u) => u,
            Err(e) => {
                warn!("WebChat auth failed from {peer_ip}: {e}");
                let err = ChatMessage::error(format!("authentication failed: {e}"));
                if let Ok(json) = serde_json::to_string(&err) {
                    let _ = sink.send(Message::Text(json.into())).await;
                }
                let _ = sink.send(Message::Close(None)).await;
                state.release_connection(&rate_limit_id).await;
                return;
            }
        }
    };

    let origin = credential.as_ref().map(ChatCredential::origin)
        .unwrap_or(duduclaw_auth::acl::ContextOrigin::Other);
    MAIN_CREDENTIAL_ORIGIN.scope(origin, async {
    // Ownership anchor. The authenticated user is the only durable identity this
    // socket has; the per-connection random suffix is NOT one. Keying sessions by
    // the connection (the previous behaviour) meant every page reload minted a
    // new "owner", so the resume guard rejected the user's own conversations —
    // history was readable over the dashboard RPC but never continuable, which
    // read as "the chat keeps resetting itself".
    let rate_limit_id = if is_widget_visitor(&auth_user) {
        // Widget identities are minted per socket, so retain the IP reservation.
        rate_limit_id
    } else {
        let authenticated_key = format!("webchat:user:{}", webchat_owner_tag(&auth_user));
        if !state.acquire_connection(&authenticated_key).await {
            state.release_connection(&rate_limit_id).await;
            state.log_user_limit_if_allowed(&authenticated_key);
            let frame = connection_limits::limit_error_frame(
                WEBCHAT_USER_LIMIT_CODE,
                connection_limits::WEBCHAT_USER_LIMIT_MESSAGE,
            );
            if let Ok(json) = serde_json::to_string(&frame) {
                let _ = sink.send(Message::Text(json.into())).await;
            }
            let _ = sink
                .send(connection_limits::limit_close_frame(WEBCHAT_USER_LIMIT_CODE))
                .await;
            return;
        }
        state.release_connection(&rate_limit_id).await;
        authenticated_key
    };

    let owner_tag = webchat_owner_tag(&auth_user);
    let user_id = format!("webchat:{owner_tag}:{session_suffix}");

    info!("WebChat connection established: {user_id}");

    // The default (main) agent id — still needed later for resume-ownership
    // checks; the rest of the session_info fields are built by the shared helper.
    let agent_id = {
        let reg = state.ctx.registry.read().await;
        reg.main_agent()
            .map(|a| a.config.agent.name.clone())
            .unwrap_or_default()
    };

    // Admin/widget hello keeps the legacy frame; other dashboard accounts
    // receive their resolved partner without creating a session.
    let session_id = format!("webchat:{user_id}");
    let info_msg = access::user_session_info(&state, &session_id, None, &auth_user).await;
    if let Ok(json) = serde_json::to_string(&info_msg) {
        let _ = sink.send(Message::Text(json.into())).await;
    }

    // The (session_id, agent) pair the LAST session_info frame announced —
    // when an agent-config change lands, we rebuild + re-send exactly this
    // pair (as a `refresh: true` frame) so an open tab picks up new
    // name/icon/model without touching the client's session state.
    let mut announced_sid = session_id.clone();
    let mut announced_agent: Option<String> = None;
    // Only a successful first-turn lookup of an absent session grants this exemption.
    // Never learn ids from resume or subscribe frames, and never share across sockets.
    let mut new_sessions: HashSet<String> = HashSet::new();
    let mut cfg_rx = crate::channel_reply::agent_config_events().subscribe();

    // Heartbeat: send ping every 30s, close if no pong in 60s
    let mut heartbeat_interval = tokio::time::interval(liveness::PING_INTERVAL);
    // B10: liveness counts every frame read and every finished turn (see
    // `liveness`). Turns run independently, so this loop also reads pongs
    // while a reply is in flight.
    let live = liveness::Liveness::new();

    let (out_tx, mut out_rx) = turns::outbound_channel();
    let subscription = state.subscriptions.register(&auth_user, out_tx.clone());
    let (_thread_bus, mut thread_rx) = crate::member_thread::live::subscribe(&state.ctx.home_dir, &auth_user);
    let writer_state = state.clone();
    let writer_credential = credential.clone();
    let mut writer = tokio::spawn(async move {
        let mut recovery = crate::handlers::live_context::SocketRecovery::default();
        while let Some(frame) = out_rx.recv().await {
            if frame.deliver_live(&writer_state, writer_credential.as_ref(), &mut recovery, &mut sink, &socket_gate)
                .await.is_err() { break; }
        }
    });
    let mut sink = turns::SocketSender(out_tx.clone());

    let downstream_stop = Arc::new(tokio::sync::Semaphore::new(1));

    // Message processing loop
    let mut recovery = crate::handlers::live_context::SocketRecovery::default();
    loop {
        tokio::select! {
            _ = &mut writer => {
                state.release_connection(&rate_limit_id).await;
                return;
            },
            // Heartbeat tick
            _ = heartbeat_interval.tick() => {
                let validity = state.chat_credential_validity(credential.as_ref(), true).await;
                recovery.observe(validity, true);
                if recovery.closed() {
                    let _ = sink.send(Message::Close(None)).await;
                    break;
                }
                if live.timed_out() {
                    warn!("WebChat heartbeat timeout: {user_id}");
                    break;
                }
                if sink.send(Message::Ping(vec![].into())).await.is_err() {
                    break;
                }
            }
            // Agent config changed (dashboard `agents.update` → registry
            // re-scan) — re-announce the current header so the open tab
            // reflects the new name/icon/model immediately. `Lagged` still
            // refreshes (we only need "something changed", not each event);
            // `Closed` is unreachable (static sender) but harmless to ignore.
            update = thread_rx.recv() => {
                let Ok(update) = update else { continue; };
                if matches!(credential.as_ref(), Some(ChatCredential::Member(_))) { continue; }
                if state.chat_credential_validity(credential.as_ref(), true).await
                    != crate::handlers::live_context::SocketValidity::Valid { continue; }
                let Ok(Some(user)) = state.user_db.live_user_context(&auth_user) else { continue; };
                if !crate::member_thread::live::visible(&state.ctx.home_dir, &state.ctx.session_manager, &user, &update).await
                    || state.authorize_resume_target(&auth_user, &update.agent_id).await.is_err() { continue; }
                let frame = serde_json::json!({"type":"thread.updated", "thread_id":update.thread_id});
                if sink.send(Message::Text(frame.to_string().into())).await.is_err() { break; }
            }
            cfg_ev = cfg_rx.recv() => {
                use tokio::sync::broadcast::error::RecvError;
                if !matches!(cfg_ev, Err(RecvError::Closed)) {
                    let validity = state.chat_credential_validity(credential.as_ref(), false).await;
                    if !recovery.observe(validity, false) {
                        if recovery.closed() { let _ = sink.send(Message::Close(None)).await; break; }
                        continue;
                    }
                    let mut info = access::user_session_info(
                        &state, &announced_sid, announced_agent.as_deref(), &auth_user,
                    ).await;
                    if let ChatMessage::SessionInfo { ref mut refresh, .. } = info {
                        *refresh = true;
                    }
                    if let Ok(json) = serde_json::to_string(&info) {
                        if sink.send(Message::Text(json.into())).await.is_err() {
                            break;
                        }
                    }
                }
            }
            msg_opt = stream.next() => {
                let msg = match msg_opt {
                    Some(Ok(m)) => m,
                    Some(Err(e)) => {
                        warn!("WebChat receive error: {e}");
                        break;
                    }
                    None => break,
                };

                // Touches again when this frame's handling ends, however it ends.
                let _busy = live.busy();
                #[allow(clippy::collapsible_match)]
                match msg {
                    Message::Text(text) => {
                        if let Some(ChatCredential::Member(ctx)) = credential.as_ref() {
                            let validity = state.chat_credential_validity(credential.as_ref(), true).await;
                            if validity != crate::handlers::live_context::SocketValidity::Valid {
                                let _ = sink.send(Message::Close(None)).await;
                                break;
                            }
                            if let Err(e) = crate::member_keys::record_call(&state.ctx.home_dir, &state.user_db,
                                ctx, "webchat.command", true) {
                                let error = serde_json::json!({"type": "error", "code": if e == "member_key_rate_limited" {
                                    "member_key_rate_limited" } else { "member_key_refused" }, "message": "member key call refused"});
                                let _ = sink.send(Message::Text(error.to_string().into())).await;
                                continue;
                            }
                        }
                        // Explicit logout narrows only this authenticated socket's turns,
                        // even when the identity store is temporarily unavailable.
                        if matches!(serde_json::from_str::<ChatMessage>(&text), Ok(ChatMessage::Logout)) {
                            state.turns.logout_origin(&auth_user, &user_id, &subscription.resumed_turns());
                            subscription.clear();
                            break;
                        }
                        // Stop requests narrow authority, including after credential revocation.
                        // Reject malformed or concurrent frames before any credential I/O.
                        if let Ok(ChatMessage::CancelDownstream { downstream_ref, request_id }) = uploads::parse_message(&text) {
                            let request_id = request_id.filter(|id| assign_event_id(Some(id)).is_some());
                            let permit = match turns::downstream::admit_stop(&downstream_stop, &downstream_ref, request_id.as_deref()) {
                                Ok(permit) => permit,
                                Err(value) => {
                                    let _ = out_tx.send(turns::Outbound { route: None, identity_notice: None,
                                        message: Message::Text(value.to_string().into()), ack: None, deadline: None }).await;
                                    continue;
                                }
                            };
                            let state = state.clone();
                            let credential = credential.clone();
                            let user = auth_user.clone();
                            let out = out_tx.clone();
                            tokio::spawn(async move {
                                let _permit = permit;
                                let value = turns::downstream::stop_request(&state, credential.as_ref(), &user,
                                    &downstream_ref, request_id.as_deref()).await;
                                let notice = turns::IdentityUnavailable::downstream(request_id);
                                let _ = out.send(turns::Outbound { route: None, identity_notice: Some(notice),
                                    message: Message::Text(value.to_string().into()), ack: None,
                                    deadline: Some(tokio::time::Instant::now() + turns::SEND_TIMEOUT) }).await;
                            });
                            continue;
                        }
                        let validity = state.chat_credential_validity(credential.as_ref(), false).await;
                        if !recovery.observe(validity, false) {
                            if recovery.closed() {
                                let _ = sink.send(Message::Close(None)).await;
                                break;
                            }
                            if validity == crate::handlers::live_context::SocketValidity::Unavailable {
                                if let Ok(ChatMessage::UserMessage { msg_id, conv, .. }) = uploads::parse_message(&text) {
                                    let _ = sink.send(turns::IdentityUnavailable::before_routing(
                                        msg_id.as_deref(), conv.as_deref(),
                                    )).await;
                                }
                            }
                            continue;
                        }
                        let chat_msg: ChatMessage = match uploads::parse_message(&text) {
                            Ok(m) => m,
                            Err(e) => {
                                let err = ChatMessage::error(format!("Invalid message format: {e}"));
                                if let Ok(json) = serde_json::to_string(&err) {
                                    let _ = sink.send(Message::Text(json.into())).await;
                                }
                                continue;
                            }
                        };

                        let (chat_msg, subscribe_only) = match chat_msg {
                            ChatMessage::Subscribe { session_id: wanted, conv } => {
                                subscription.clear();
                                let Some(wanted) = wanted.filter(|sid| !sid.trim().is_empty()) else {
                                    let _ = sink.send(Message::Text(serde_json::json!({"type":"subscribed", "session_id":null, "conv":conv}).to_string().into())).await;
                                    continue;
                                };
                                // Force the existing resume path; never mint a session on subscribe.
                                if wanted == session_id {
                                    let _ = sink.send(subscription_unavailable(&wanted, conv.as_deref())).await;
                                    continue;
                                }
                                (ChatMessage::UserMessage { content: String::new(), context: None, session_id: Some(wanted),
                                    agent: None, attachments: Vec::new(), conv, msg_id: None }, true)
                            }
                            message => (message, false),
                        };
                        match chat_msg {
                            ChatMessage::Logout => unreachable!("handled before credential check"),
                            ChatMessage::UserMessage { content, context, session_id: custom_session, agent: requested_agent, attachments, conv, msg_id } => {
                                let arrival_seq = crate::trigger_route::pending::next_seq();
                                // Reuse one event for admission and delayed command handling,
                                // including legacy clients without a message id.
                                let assign_event = Some(assign_event_id(msg_id.as_deref())
                                    .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()));
                                let mut sink = turns::TurnSink::new(
                                    out_tx.clone(), custom_session.as_deref().unwrap_or(&session_id),
                                    sanitize_conv_nonce(conv.as_deref()), msg_id.as_deref().unwrap_or(""),
                                );
                                // ── Forced password-change gate ──────────
                                // Mirrors `handlers.rs::dispatch`'s gate on the
                                // dashboard WS path (same error code, so a
                                // frontend can branch on one constant regardless
                                // of transport): the socket stayed open (see
                                // `authenticate_with`'s doc comment) but every
                                // turn gets a guidance-only reply instead of
                                // reaching the agent, until the account's
                                // `must_change_password` flag clears via the
                                // dashboard. Not a silent drop — the visitor
                                // sees exactly why nothing happened.
                                if must_change_password {
                                    let err = ChatMessage::error_coded(
                                        "此帳號尚未設定密碼，請先前往帳號設定完成密碼變更後再繼續使用。",
                                        crate::handlers::MUST_CHANGE_PASSWORD_ERROR_CODE,
                                    );
                                    if let Ok(json) = serde_json::to_string(&err) {
                                        let _ = sink.send(Message::Text(json.into())).await;
                                    }
                                    continue;
                                }
                                // Sanitize the client conversation nonce once —
                                // it scopes the session bucket AND is echoed on
                                // every reply frame so the browser attributes the
                                // reply to the conversation that started it.
                                let conv_nonce = sanitize_conv_nonce(conv.as_deref());
                                // ── L1: resolve the requested conversation partner ──
                                // A non-empty `agent` must resolve to a loaded
                                // agent; an unknown id fails closed with an error
                                // frame rather than silently answering as the
                                // main agent (identity-mixing guard). Absent →
                                // default-agent path (byte-compatible).
                                let requested_agent = requested_agent
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty());
                                let requested_agent: Option<String> = match requested_agent {
                                    Some(name) => {
                                        // For an owned old conversation, first resolve its stored
                                        // partner below before checking target access, even if the
                                        // client names it. Refusals use the uniform target error.
                                        let owned_resume = custom_session.as_deref()
                                            .map(str::trim)
                                            .filter(|sid| !sid.is_empty() && *sid != session_id)
                                            .is_some_and(|sid| owns_webchat_session(sid, &owner_tag) && !ag_ui::is_session(sid));
                                        let defer_to_stored_partner = owned_resume
                                            && !is_widget_visitor(&auth_user)
                                            && !matches!(state.acl_snapshot(&auth_user).await,
                                                Ok(s) if s.role() == duduclaw_auth::UserRole::Admin);
                                        if !defer_to_stored_partner {
                                            let exists = {
                                                let reg = state.ctx.registry.read().await;
                                                reg.get(name).is_some()
                                            };
                                            if !exists {
                                                warn!(user = %auth_user, agent = %name, "WebChat target unavailable: unknown agent");
                                                let err = state.target_error(&auth_user,
                                                    ChatMessage::error(format!("unknown agent: {name}"))).await;
                                                if let Ok(json) = serde_json::to_string(&err) {
                                                    let _ = sink.send(Message::Text(json.into())).await;
                                                }
                                                continue;
                                            }
                                            // ── C-ACL (P0-S1, 2026-08 audit): explicit
                                            // agent selection was previously gated on
                                            // NOTHING beyond "does this agent exist" —
                                            // any logged-in user (employee, manager)
                                            // could address any agent by name. Admins
                                            // pass unconditionally; everyone else must
                                            // hold a binding (any access level — see
                                            // `acl_allows_agent`). Checked per-message
                                            // (every `user_message` frame re-resolves
                                            // it), which is also what bounds the
                                            // "unbind but JWT keeps stale
                                            // access_levels" staleness window to
                                            // `ACL_CACHE_TTL` instead of the JWT's full
                                            // lifetime. The default path below resolves
                                            // non-admins from their current assignment.
                                            if let Err(frame) = state.authorize_target(&auth_user, name, false).await {
                                                sink.frame(frame).await;
                                                continue;
                                            }
                                            if !state.agent_access_allowed(&auth_user, name).await {
                                                warn!(
                                                    user = %auth_user, agent = %name,
                                                    "WebChat agent selection denied: not admin and not bound"
                                                );
                                                let err = state.target_error(&auth_user, ChatMessage::error_coded(
                                                    "你沒有與此 AI 員工對話的權限，請聯絡管理員",
                                                    "agent_forbidden",
                                                )).await;
                                                if let Ok(json) = serde_json::to_string(&err) {
                                                    let _ = sink.send(Message::Text(json.into())).await;
                                                }
                                                continue;
                                            }
                                        }
                                        Some(name.to_string())
                                    }
                                    None => None,
                                };

                                // ── WP3: resume-vs-new session resolution ──
                                // The connection announces its own auto session id
                                // (`session_id`) in the `session_info` frame on
                                // connect; the client echoes it on every turn of
                                // the *current* conversation. A `session_id` that
                                // DIFFERS from the connection's own id is a RESUME
                                // request for a stored past session: it must
                                // already exist (fail closed — never silently open
                                // a new one), and a named `agent` must match the
                                // session's stored owner. Absent / own-id → the
                                // new-or-continue path, byte-compatible with the
                                // pre-WP3 behaviour (including the per-agent
                                // `#agent:` suffix).
                                let requested_sid = custom_session
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty());
                                let is_resume = matches!(requested_sid, Some(s) if s != session_id);

                                let sid_owned;
                                let sid: &str;
                                // The agent the reply actually routes to. On resume
                                // it is adopted from the stored session when the
                                // client didn't name one; otherwise it is the
                                // client's requested agent (None = main/default).
                                let mut effective_agent: Option<String> = requested_agent.clone();

                                if is_resume {
                                    let want = requested_sid.unwrap().to_string();

                                    // Authenticated users retain a stable ownership tag across
                                    // sockets. Widget identities rotate per connection; their
                                    // previous visit and every other user's sessions stay denied.
                                    let mut owns_session = owns_webchat_session(&want, &owner_tag) && !ag_ui::is_session(&want);
                                    if owns_session {
                                        if let Some(ChatCredential::Member(ctx)) = credential.as_ref() {
                                            // A matching id is not stored-origin authority. Missing,
                                            // unknown or external origins never admit a key resume.
                                            owns_session = (new_sessions.contains(&want)
                                                || state.member_conversation_allowed(credential.as_ref()).await)
                                                && match state.ctx.session_manager.session_origin(&want).await {
                                                Ok(origin) => crate::history_privacy::key_class_allowed(ctx,
                                                    &crate::history_privacy::classify(&want, origin.as_ref(), &ctx.user_id)),
                                                Err(_) => false,
                                            };
                                        }
                                    }
                                    if !owns_session {
                                        warn!(
                                            "WebChat resume denied: session {want} not owned by this user"
                                        );
                                        if subscribe_only {
                                            let _ = sink.send(subscription_unavailable(&want, conv_nonce.as_deref())).await;
                                            continue;
                                        }
                                        let err = ChatMessage::error("conversation not found");
                                        if let Ok(json) = serde_json::to_string(&err) {
                                            let _ = sink.send(Message::Text(json.into())).await;
                                        }
                                        continue;
                                    }

                                    let stored = state.ctx.session_manager.session_agent(&want).await;
                                    let stored = match stored {
                                        Ok(None) if subscribe_only => Ok(state.turns.pending_agent(&auth_user, &want)),
                                        result => result,
                                    };
                                    match stored {
                                        Ok(Some(stored_agent)) => {
                                            if let Err(error) = crate::member_thread::live::authorize_anchor(
                                                &state.ctx.home_dir, &state.ctx.session_manager, &auth_user,
                                                &stored_agent, &want, matches!(credential.as_ref(), Some(ChatCredential::Member(_))),
                                            ).await {
                                                sink.frame(ChatMessage::error(error)).await;
                                                continue;
                                            }
                                            if let Err(frame) = state.authorize_resume_target(&auth_user, &stored_agent).await {
                                                if subscribe_only {
                                                    let _ = sink.send(subscription_unavailable(&want, conv_nonce.as_deref())).await;
                                                } else {
                                                    sink.frame(frame).await;
                                                }
                                                continue;
                                            }
                                            // Identity guard: a named agent must own
                                            // the resumed session.
                                            if let Some(a) = &requested_agent {
                                                if a != &stored_agent {
                                                    let err = ChatMessage::error(
                                                        "this conversation belongs to a different AI staff member",
                                                    );
                                                    if let Ok(json) = serde_json::to_string(&err) {
                                                        let _ = sink.send(Message::Text(json.into())).await;
                                                    }
                                                    continue;
                                                }
                                            }
                                            if requested_agent.is_some()
                                                && !state.agent_access_allowed(&auth_user, &stored_agent).await
                                            {
                                                warn!(user = %auth_user, agent = %stored_agent,
                                                    "WebChat resume explicit selection denied");
                                                sink.frame(state.target_error(&auth_user, ChatMessage::error_coded(
                                                    "你沒有與此 AI 員工對話的權限，請聯絡管理員", "agent_forbidden",
                                                )).await).await;
                                                continue;
                                            }
                                            // Route to the session's true owner. The
                                            // main/default agent keeps the
                                            // byte-compatible default path (None);
                                            // any other agent must still be loaded.
                                            if stored_agent == agent_id {
                                                effective_agent = None;
                                            } else {
                                                let loaded = {
                                                    let reg = state.ctx.registry.read().await;
                                                    reg.get(&stored_agent).is_some()
                                                };
                                                if !loaded {
                                                    let err = ChatMessage::error(
                                                        "the AI staff member for this conversation is no longer available",
                                                    );
                                                    if let Ok(json) = serde_json::to_string(&err) {
                                                        let _ = sink.send(Message::Text(json.into())).await;
                                                    }
                                                    continue;
                                                }
                                                // Non-admin main/default targets were refused above;
                                                // retain the existing extra resume check for other agents.
                                                if resume_needs_acl_check(&stored_agent, &agent_id)
                                                    && !state
                                                        .may_resume_into(&auth_user, &stored_agent, &want, &user_id)
                                                        .await
                                                {
                                                    warn!(
                                                        user = %auth_user, agent = %stored_agent,
                                                        "WebChat resume denied: agent binding revoked since session was stored"
                                                    );
                                                    let err = state.target_error(&auth_user, ChatMessage::error_coded(
                                                        "你沒有與此 AI 員工對話的權限，請聯絡管理員",
                                                        "agent_forbidden",
                                                    )).await;
                                                    if let Ok(json) = serde_json::to_string(&err) {
                                                        let _ = sink.send(Message::Text(json.into())).await;
                                                    }
                                                    continue;
                                                }
                                                effective_agent = Some(stored_agent.clone());
                                            }
                                            // Resume writes into the stored session
                                            // verbatim — no re-suffixing.
                                            sid_owned = want;
                                            sid = &sid_owned;

                                            // Echo the effective session so the
                                            // client can confirm the resume took and
                                            // refresh the header to the owning agent.
                                            let info = access::user_session_info(
                                                &state, sid, effective_agent.as_deref(), &auth_user,
                                            )
                                            .await;
                                            if let Ok(json) = serde_json::to_string(&info) {
                                                let _ = sink.send(Message::Text(json.into())).await;
                                            }
                                            announced_sid = sid_owned.clone();
                                            announced_agent = effective_agent.clone();
                                        }
                                        Ok(None) => {
                                            if subscribe_only {
                                                let _ = sink.send(subscription_unavailable(&want, conv_nonce.as_deref())).await;
                                                continue;
                                            }
                                            let err = ChatMessage::error("conversation not found");
                                            if let Ok(json) = serde_json::to_string(&err) {
                                                let _ = sink.send(Message::Text(json.into())).await;
                                            }
                                            continue;
                                        }
                                        Err(e) => {
                                            warn!("WebChat resume lookup failed: {e}");
                                            if subscribe_only {
                                                let _ = sink.send(subscription_unavailable(&want, conv_nonce.as_deref())).await;
                                                continue;
                                            }
                                            let err = ChatMessage::error("failed to load conversation");
                                            if let Ok(json) = serde_json::to_string(&err) {
                                                let _ = sink.send(Message::Text(json.into())).await;
                                            }
                                            continue;
                                        }
                                    }
                                } else {
                                    if effective_agent.is_none() {
                                        match state.resolve_new_agent(&auth_user).await {
                                            Ok(agent) => effective_agent = agent,
                                            Err(reason) => {
                                                sink.frame(access::user_session_info(&state, &session_id, None, &auth_user).await).await;
                                                sink.frame(access::assignment_error(reason)).await;
                                                continue;
                                            }
                                        }
                                    }
                                    // New / continue the current connection's
                                    // session. Compose the per-agent, per-conversation
                                    // session id — this id IS the isolation boundary
                                    // (see `compose_session_id`).
                                    sid_owned = compose_session_id(
                                        session_id.as_str(),
                                        effective_agent.as_deref(),
                                        conv_nonce.as_deref(),
                                    );
                                    sid = &sid_owned;
                                }

                                if subscribe_only {
                                    // Subscriptions do not route or establish new-session provenance.
                                    if !new_sessions.contains(sid)
                                        && !state.member_conversation_allowed(credential.as_ref()).await
                                    {
                                        let _ = sink.send(subscription_unavailable(sid, conv_nonce.as_deref())).await;
                                        continue;
                                    }
                                    subscription.subscribe(sid, conv_nonce.clone());
                                    let _ = sink.send(Message::Text(serde_json::json!({"type":"subscribed", "session_id":sid, "conv":conv_nonce}).to_string().into())).await;
                                    continue;
                                }

                                let bounded_msg_id = msg_id.as_deref()
                                    .filter(|id| assign_event_id(Some(id)).is_some());
                                let context = match validate_client_context(context) {
                                    Ok(context) => context,
                                    Err((reason, bytes)) => {
                                        let event = duduclaw_security::audit::AuditEvent::new(
                                            "webchat_context_rejected",
                                            effective_agent.as_deref().unwrap_or(&agent_id),
                                            duduclaw_security::audit::Severity::Info,
                                            serde_json::json!({
                                                "user_id": auth_user, "session_id": sid,
                                                "bytes": bytes, "reason": reason,
                                            }),
                                        );
                                        duduclaw_security::audit::append_audit_event(&state.ctx.home_dir, &event);
                                        turns::TurnSink::new(
                                            out_tx.clone(), sid, conv_nonce.clone(), bounded_msg_id.unwrap_or(""),
                                        ).frame(ChatMessage::error_coded(
                                            "\u{60c5}\u{5883}\u{8aaa}\u{660e}\u{9577}\u{5ea6}\u{8d85}\u{51fa}\u{4e0a}\u{9650}\u{ff0c}\u{8acb}\u{7e2e}\u{77ed}\u{5f8c}\u{91cd}\u{8a66}\u{3002}", "context_too_large",
                                        )).await;
                                        continue;
                                    }
                                };
                                if context.is_some() && content.trim().is_empty() && attachments.is_empty() {
                                    turns::TurnSink::new(
                                        out_tx.clone(), sid, conv_nonce.clone(), bounded_msg_id.unwrap_or(""),
                                    ).frame(ChatMessage::error_coded("\u{8acb}\u{8f38}\u{5165}\u{8a0a}\u{606f}\u{6216}\u{9644}\u{4e0a}\u{6a94}\u{6848}\u{3002}", "empty_message")).await;
                                    continue;
                                }

                                // ── `@` routing (D6): a message may call another
                                // employee the account may use, for this message
                                // only; a forbidden call is refused here, before
                                // any model call. The
                                // main employee remains Admin-only.
                                // Chat commands keep the selected employee.
                                // The message an armed `/交辦 @name` was waiting
                                // for becomes that task (rights checked again).
                                // Consume an armed assignment at arrival, before @ routing.
                                // Commands arm on admission below, even while their reply waits in FIFO.
                                if !crate::chat_commands::is_command(&content) {
                                    if let Some(frame) = Box::pin(route::pending_assign_reply(
                                        &state, &auth_user, &content, effective_agent.as_deref(),
                                        &agent_id, sid, &user_id, conv_nonce.clone(),
                                        assign_event.as_deref(), arrival_seq,
                                    )).await {
                                        sink.frame(frame).await;
                                        continue;
                                    }
                                }
                                let resume_acl = is_resume && effective_agent.is_some();
                                let routed = if let Some(routed) = thread_route(sid, effective_agent.as_deref()) {
                                    routed
                                } else if crate::chat_commands::is_command(&content) {
                                    route::WebRoute { agent: effective_agent.clone(), switched: false, called: false }
                                } else {
                                    match route::decide_webchat_route(
                                        &state,
                                        &auth_user,
                                        &content,
                                        effective_agent.as_deref(),
                                        &agent_id,
                                        sid,
                                        &user_id,
                                    ).await {
                                        Ok(routed) => routed,
                                        Err(frame) => {
                                            if let Ok(json) = serde_json::to_string(&*frame) {
                                                let _ = sink.send(Message::Text(json.into())).await;
                                            }
                                            continue;
                                        }
                                    }
                                };
                                // A call to another employee answers in that
                                // employee's own session bucket (the session id is
                                // the isolation boundary), never in the selected
                                // employee's history.
                                let sid_rerouted;
                                let sid: &str = if routed.switched {
                                    sid_rerouted = compose_session_id(
                                        session_id.as_str(),
                                        routed.agent.as_deref().filter(|a| *a != agent_id),
                                        conv_nonce.as_deref(),
                                    );
                                    &sid_rerouted
                                } else {
                                    sid
                                };
                                let effective_agent: Option<String> = routed.agent;
                                if let Err(frame) = state.authorize_target(
                                    &auth_user, effective_agent.as_deref().unwrap_or(&agent_id), true,
                                ).await {
                                    sink.frame(frame).await;
                                    continue;
                                }
                                if !is_widget_visitor(&auth_user)
                                    && !matches!(state.acl_snapshot(&auth_user).await, Ok(s) if s.role() == duduclaw_auth::UserRole::Admin)
                                {
                                    let mut info = access::user_session_info(&state, sid, effective_agent.as_deref(), &auth_user).await;
                                    if let ChatMessage::SessionInfo { refresh, .. } = &mut info { *refresh = true; }
                                    sink.frame(info).await;
                                    announced_sid = sid.to_owned();
                                    announced_agent = effective_agent.clone();
                                }

                                // The agent id used for chat-command handling /
                                // contract enforcement — the routed agent when one
                                // was selected/adopted/called, else the default main agent.

                                let msg_id = bounded_msg_id.map(str::to_owned)
                                    .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
                                let turn_sink = turns::TurnSink::new(
                                    out_tx.clone(), sid, conv_nonce.clone(), &msg_id,
                                ).acknowledged();
                                let cancel_principal = turns::cancel_principal(&auth_user, peer_ip);
                                // Routing and ownership checks above may await. Recheck
                                // the credential before reserving or starting any turn.
                                let validity = state.chat_credential_validity(credential.as_ref(), true).await;
                                if !recovery.observe(validity, false) {
                                    if recovery.closed() { break; }
                                    turn_sink.identity_unavailable(validity, true).await;
                                    continue;
                                }
                                let entry_result = entry::check(
                                    &state, &auth_user, effective_agent.as_deref().unwrap_or(&agent_id),
                                    sid, &user_id, &content, !attachments.is_empty(), &msg_id,
                                ).await;
                                // A refused file must not disable an emergency stop or
                                // a repair command. Report and discard the refused files,
                                // then let the runner execute the exempt command.
                                let exempt_files = entry_result.is_err() && !attachments.is_empty() && entry::continues_without_files(&content);
                                if let Err(text) = entry_result {
                                    turn_sink.frame(ChatMessage::error(&text)).await;
                                    if !exempt_files { continue; }
                                }
                                let attachments = if exempt_files { Vec::new() } else { match uploads::admit(&state.ctx.home_dir, &auth_user, attachments).await {
                                    Ok(files) => files,
                                    Err(error) => {
                                        turn_sink.frame(ChatMessage::error_coded(error, "attachment_upload_refused")).await;
                                        continue;
                                    }
                                }};
                                let admission_generation = state.ctx.session_manager.turn_generation(sid).await.ok().flatten();
                                // Only the final routed id can establish socket-local provenance.
                                // An @ call may replace a new selected session with an old one.
                                let existing_conversation = if matches!(credential.as_ref(), Some(ChatCredential::Member(_))) {
                                    match state.ctx.session_manager.session_agent(sid).await {
                                        Ok(Some(_)) => !new_sessions.contains(sid),
                                        Ok(None) => {
                                            if new_sessions.len() < MAX_SOCKET_NEW_SESSIONS {
                                                new_sessions.insert(sid.to_owned());
                                            }
                                            // At capacity, retain the strict lookup on future turns.
                                            false
                                        }
                                        Err(_) => {
                                            turn_sink.frame(ChatMessage::error("conversation not found")).await;
                                            continue;
                                        }
                                    }
                                } else { false };

                                if existing_conversation && !state.member_conversation_allowed(credential.as_ref()).await {
                                    turn_sink.frame(ChatMessage::error("conversation not found")).await;
                                    continue;
                                }
                                match Box::pin(state.turns.admit_persistent(
                                    state.approvals.as_ref(), &cancel_principal, &auth_user, sid, conv_nonce.clone(), &msg_id,
                                    turns::configured_limit(&state.ctx.home_dir),
                                    turns::configured_global_limit(&state.ctx.home_dir),
                                )).await {
                                    Ok(mut ticket) => {
                                        ticket.admission_generation = admission_generation;
                                        let validity = state.chat_credential_validity(credential.as_ref(), true).await;
                                        recovery.observe(validity, false);
                                        if !turns::credential_allows_turn(validity, &turn_sink).await {
                                            if recovery.closed() { break; }
                                            continue;
                                        }
                                        if existing_conversation && !state.member_conversation_allowed(credential.as_ref()).await {
                                            turn_sink.frame(ChatMessage::error("conversation not found")).await;
                                            continue;
                                        }
                                        // Commands can arm an assignment at admission. From this
                                        // point they have begun and cannot truthfully be cancelled.
                                        if crate::chat_commands::is_command(&content) && !ticket.begin_delivery() {
                                            continue;
                                        }
                                        let access = state.sender_access(&auth_user).await;
                                        let caller = crate::trigger_route::assign::AssignCaller {
                                            home: &state.ctx.home_dir, channel: "webchat", conversation: sid,
                                            sender: if is_widget_visitor(&auth_user) { "" } else { &auth_user },
                                            event: assign_event.as_deref(), seq: arrival_seq,
                                            fallback: effective_agent.as_deref().or(Some(&agent_id)), access,
                                        };
                                        crate::trigger_route::assign::arm_on_admission(
                                            &*state.ctx.registry.read().await, &content, &caller,
                                        );
                                        let input = turns::TurnInput {
                                            state: state.clone(), auth_user: auth_user.clone(),
                                            credential: credential.clone(),
                                            user_id: user_id.clone(), agent_id: agent_id.clone(),
                                            effective_agent, requested_agent, sid: sid.to_owned(), conv_nonce,
                                            content, context, attachments, assign_event, arrival_seq,
                                            resume_acl: resume_acl || routed.called,
                                        };
                                        ticket.stage(&input);
                                        ticket.set_origin(input.effective_agent.as_deref().unwrap_or(&input.agent_id), &user_id);
                                        if let Some(notice) = ticket.queue_notice(turns::configured_limit(&state.ctx.home_dir)) {
                                            turn_sink.value(serde_json::json!({"type":"turn_queued", "admission":notice})).await;
                                        }
                                        subscription.subscribe(sid, input.conv_nonce.clone());
                                        tokio::spawn(turns::execute(input, turn_sink, ticket));
                                    }
                                    Err(error) => {
                                        let employee = effective_agent.as_deref().unwrap_or(&agent_id);
                                        // Ordinary gateway event log, never the hash-chained security audit.
                                        error.log_refusal(&auth_user, employee);
                                        let mut value = turn_admission_error(error.code(), sid, conv_nonce.as_deref(), &msg_id);
                                        if !is_widget_visitor(&auth_user) && !sid.starts_with("odoolivechat:") {
                                            value["admission"] = serde_json::to_value(&error).unwrap();
                                        }
                                        let _ = out_tx.send(turns::Outbound { route: None, identity_notice: None, message: Message::Text(value.to_string().into()), ack: None, deadline: None }).await;
                                    }
                                }
                            }
                            ChatMessage::CancelDownstream { .. } => unreachable!("handled before credential check"),
                            ChatMessage::Cancel { request_id, session_id: cancel_sid, conv, msg_id } => {
                                let request_id = request_id.filter(|id| assign_event_id(Some(id)).is_some())
                                    .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
                                let accepted = state.turns.cancel(
                                    &auth_user, cancel_sid.as_deref(), conv.as_deref(), msg_id.as_deref(),
                                    Some(&request_id),
                                );
                                let value = if let Ok(outcome) = accepted {
                                    serde_json::json!({"type":"cancel_accepted", "request_id":request_id,
                                        "session_id":cancel_sid, "conv":conv, "msg_id":msg_id, "cancel_outcome":outcome})
                                } else {
                                    serde_json::json!({"type":"error", "code":"turn_not_found",
                                        "message":"Pending conversation not found or ambiguous", "request_id":request_id})
                                };
                                let frame = turns::Outbound { route: None, identity_notice: None,
                                    message: Message::Text(value.to_string().into()),
                                    ack: None, deadline: None,
                                };
                                let _ = out_tx.send(frame).await;

                            }
                            _ => {
                                // Client sent an unexpected message type
                                let err = ChatMessage::error("Only user_message is accepted from client");
                                if let Ok(json) = serde_json::to_string(&err) {
                                    let _ = sink.send(Message::Text(json.into())).await;
                                }
                            }
                        }
                    }
                    Message::Ping(data) => {
                        if sink.send(Message::Pong(data)).await.is_err() {
                            break;
                        }
                    }
                    Message::Pong(_) => {}
                    Message::Close(_) => {
                        info!("WebChat connection closed by client: {user_id}");
                        break;
                    }
                    _ => {}
                }
            }
        }
    }

    writer.abort();
    let _ = writer.await;
    state.release_connection(&rate_limit_id).await;
    info!("WebChat connection terminated: {user_id}");
    }).await;
}

/// Build a `session_info` frame for `session_id` describing the agent that will
/// answer (`agent = None` → the main/default agent). WP3 uses this to echo the
/// effective session on resume so the client can confirm the switch and refresh
/// its header. Falls back to the fixed product name when no agent is
/// loaded — mirrors the connect-time computation.
async fn build_session_info_frame(
    state: &WebChatState,
    session_id: &str,
    agent: Option<&str>,
) -> ChatMessage {
    let (agent_name, agent_icon, resolved_id, model_id) = {
        let reg = state.ctx.registry.read().await;
        let resolved = match agent {
            Some(a) => reg.get(a),
            None => reg.main_agent(),
        };
        match resolved {
            Some(a) => (
                a.config.agent.display_name.clone(),
                a.config.agent.icon.clone(),
                a.config.agent.name.clone(),
                {
                    let settings = crate::runtime_config::load_runtime_settings(&a.dir);
                    let preferred = settings.preferred_model.as_deref().unwrap_or(&a.config.model.preferred);
                    crate::runtime_config::runnable_model(&a.config.agent.name, preferred, settings.provider).into_owned()
                },
            ),
            None => (
                "DuDuClaw".to_string(),
                // No agent ⇒ no agent icon. Empty lets the client draw its
                // own product mark (the 🐾 glyph is no longer the logo).
                String::new(),
                String::new(),
                // No agent ⇒ the reply path falls back to this same default
                // (channel_reply), so display it instead of an empty label.
                duduclaw_core::types::DEFAULT_PREFERRED_MODEL.to_string(),
            ),
        }
    };
    let supports_vision = if resolved_id.is_empty() {
        false
    } else {
        let agent_dir = state.ctx.home_dir.join("agents").join(&resolved_id);
        let provider = crate::runtime_config::agent_runtime_provider(&agent_dir);
        crate::model_capabilities::supports_vision(provider, &model_id)
    };
    ChatMessage::SessionInfo {
        session_id: session_id.to_string(),
        agent_name,
        agent_icon,
        supports_vision,
        model: model_id,
        refresh: false,
        resolved_agent: None,
        assignment_error: None,
    }
}

/// Sanitize a client-supplied conversation nonce (dashboard "conversation" id).
///
/// The nonce (a) scopes a webchat turn to its own server-side session bucket and
/// (b) is echoed on every reply frame so the browser attributes a finished reply
/// to the conversation that started it. Because it is interpolated into a session
/// id, it must not carry the `:` / `#` structural separators nor arbitrary text:
/// keep only `[A-Za-z0-9_-]`, cap the length, and return `None` for empty/garbage
/// so the caller falls back to the connection's default single-bucket behaviour.
fn sanitize_conv_nonce(raw: Option<&str>) -> Option<String> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(64)
        .collect();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

/// Compose the per-conversation server-side session id from the connection's
/// base session id, the (optional) routed agent, and the (optional, already
/// sanitized) conversation nonce.
///
/// Isolation invariant (the reason this is a named, tested function rather than
/// inline formatting): two dashboard conversations on the same connection must
/// land in DIFFERENT session buckets so their histories never mix. The channel
/// reply path derives the model's context solely from
/// `SessionManager::get_messages(session_id)` and folds it into the prompt — the
/// fresh-spawn `claude -p` path carries NO CLI-side session state (the legacy
/// `--resume` path was removed). This id is therefore the ONLY isolation
/// boundary: a distinct `#conv:<nonce>` yields a distinct history bucket; an
/// absent nonce keeps the byte-compatible single-bucket id (backward compatible
/// with clients that don't send one). The channel prefix (everything before the
/// first `:`) stays `webchat` so the access gate still classifies it.
pub(crate) fn compose_session_id(base: &str, agent: Option<&str>, conv_nonce: Option<&str>) -> String {
    let mut composed = base.to_string();
    if let Some(a) = agent {
        composed = format!("{composed}#agent:{a}");
    }
    if let Some(c) = conv_nonce {
        composed = format!("{composed}#conv:{c}");
    }
    composed
}

/// Recognize the reserved base-session slot, with an anchored delimiter.
pub(crate) fn is_thread_anchor(session: &str) -> bool {
    let mut parts = session.splitn(4, ':');
    matches!((parts.next(), parts.next(), parts.next(), parts.next()),
        (Some("webchat"), Some("webchat"), Some(_), Some(slot)) if slot.strip_prefix("thread-").is_some())
}

fn thread_route(session: &str, agent: Option<&str>) -> Option<route::WebRoute> {
    is_thread_anchor(session).then(|| route::WebRoute {
        agent: agent.map(str::to_owned), switched: false, called: false,
    })
}

/// A fresh dashboard conversation, owned by the same identity as socket sessions.
pub(crate) fn continued_session_id(user: &str, agent: &str) -> String {
    compose_session_id(
        &format!("webchat:webchat:{}:cont-{}", webchat_owner_tag(user), uuid::Uuid::new_v4()),
        Some(agent), None,
    )
}

/// Validate the complete batch before creating any file. Save failures roll back
/// only files created by this batch; the durable quota reservation stays charged.
#[cfg(test)]
async fn save_webchat_attachments(
    base_dir: &std::path::Path,
    attachments: &[ChatAttachment],
) -> std::result::Result<Vec<String>, String> {
    save_owned_webchat_attachments(base_dir, attachments).await.map(|(refs, _)| refs)
}

async fn save_owned_webchat_attachments(
    base_dir: &std::path::Path,
    attachments: &[ChatAttachment],
) -> std::result::Result<(Vec<String>, Vec<std::path::PathBuf>), String> {
    let prepared = uploads::prepare(attachments).await?;
    let mut refs = Vec::new();
    let mut paths = Vec::new();
    for att in prepared {
        let path = match crate::media::save_webchat_attachment_in_base(base_dir, &att.data, &att.filename).await {
            Ok(path) => path,
            Err(error) => {
                rollback_owned_webchat_archives(&paths).await;
                return Err(error);
            }
        };
        let mime = att.mime.unwrap_or_else(|| crate::media::detect_mime(&att.data));
        let mt = crate::media::media_type_from_mime(&mime);
        refs.push(crate::media::format_attachment_ref(&mt, &att.filename, &path));
        paths.push(path);
    }
    Ok((refs, paths))
}

#[cfg(test)]
mod resume_ownership_tests {
    use super::*;

    /// The tag must be identical across connections — that is the entire fix.
    /// Keying on the per-connection UUID meant a page reload orphaned every
    /// conversation the user had just had.
    #[test]
    fn owner_tag_is_stable_for_the_same_user() {
        assert_eq!(webchat_owner_tag("user-abc"), webchat_owner_tag("user-abc"));
        assert_ne!(webchat_owner_tag("user-abc"), webchat_owner_tag("user-xyz"));
        assert_eq!(webchat_owner_tag("user-abc").len(), 12);
    }

    #[test]
    fn owner_continued_session_is_resumable_unique_and_agent_scoped() {
        let first = continued_session_id("同仁🐾", "sales");
        let second = continued_session_id("同仁🐾", "sales");
        assert_ne!(first, second);
        assert!(owns_webchat_session(&first, &webchat_owner_tag("同仁🐾")));
        assert!(!owns_webchat_session(&first, &webchat_owner_tag("別人")));
        assert!(first.ends_with("#agent:sales"));
        let base = first.strip_suffix("#agent:sales").unwrap();
        let nonce = base.strip_prefix(&format!("webchat:webchat:{}:cont-", webchat_owner_tag("同仁🐾"))).unwrap();
        assert!(uuid::Uuid::parse_str(nonce).is_ok());
    }

    /// The tag must not carry the account identifier: session ids reach the
    /// dashboard, and "who owns this conversation" is not public information.
    #[test]
    fn owner_tag_does_not_leak_the_user_id() {
        let tag = webchat_owner_tag("boss@customer.com");
        assert!(!tag.contains("boss"), "{tag}");
        assert!(!tag.contains('@'), "{tag}");
        assert!(tag.chars().all(|c| c.is_ascii_hexdigit()), "{tag}");
    }

    #[test]
    fn owner_may_resume_their_own_sessions_including_derived_ones() {
        let tag = webchat_owner_tag("user-abc");
        let base = format!("webchat:webchat:{tag}:conn1");
        assert!(owns_webchat_session(&base, &tag));
        // A different connection's suffix is still the same user — this is the
        // page-reload case that used to fail.
        assert!(owns_webchat_session(
            &format!("webchat:webchat:{tag}:conn2"),
            &tag
        ));
        // Per-agent / per-conversation derived ids.
        assert!(owns_webchat_session(
            &format!("{base}#agent:sales#conv:x1"),
            &tag
        ));
    }

    #[test]
    fn another_users_session_is_refused() {
        let mine = webchat_owner_tag("user-abc");
        let theirs = webchat_owner_tag("user-xyz");
        assert!(!owns_webchat_session(
            &format!("webchat:webchat:{theirs}:conn1"),
            &mine
        ));
    }

    #[test]
    fn cross_channel_ids_are_refused() {
        let tag = webchat_owner_tag("user-abc");
        for want in [
            "telegram:12345",
            "discord:thread:999",
            "line:U0001",
            // An internal work session (cron / delegation) is not a webchat one.
            "agent:sales#cron",
        ] {
            assert!(!owns_webchat_session(want, &tag), "accepted {want}");
        }
    }

    #[test]
    fn a_prefix_lookalike_tag_is_refused() {
        // The trailing separator is what stops `…{tag}evil:` from matching —
        // an unanchored prefix check would let a crafted id through.
        let tag = webchat_owner_tag("user-abc");
        assert!(!owns_webchat_session(
            &format!("webchat:webchat:{tag}evil:conn1"),
            &tag
        ));
    }

    #[test]
    fn an_empty_owner_tag_never_owns_anything() {
        // Fail closed: an unauthenticated/blank anchor must not become a
        // wildcard that matches every session.
        assert!(!owns_webchat_session("webchat:webchat::conn1", ""));
        assert!(!owns_webchat_session("webchat:webchat:abc:conn1", ""));
    }
}

#[cfg(test)]
mod widget_auth_tests {
    use super::*;

    #[test]
    fn widget_gate_fails_closed_on_every_miss() {
        let dir = tempfile::tempdir().unwrap();
        // No config at all.
        assert!(widget_authenticate(dir.path(), "whatever-key-1234").is_err());
        // Configured but disabled.
        std::fs::write(
            dir.path().join("config.toml"),
            "[webchat]\npublic_widget = false\nwidget_key = \"0123456789abcdef\"\n",
        )
        .unwrap();
        assert!(widget_authenticate(dir.path(), "0123456789abcdef").is_err());
        // Enabled but key too short.
        std::fs::write(
            dir.path().join("config.toml"),
            "[webchat]\npublic_widget = true\nwidget_key = \"short\"\n",
        )
        .unwrap();
        assert!(widget_authenticate(dir.path(), "short").is_err());
        // Enabled, long key, wrong presentation.
        std::fs::write(
            dir.path().join("config.toml"),
            "[webchat]\npublic_widget = true\nwidget_key = \"0123456789abcdef\"\n",
        )
        .unwrap();
        assert!(widget_authenticate(dir.path(), "0123456789abcdeX").is_err());
    }

    #[test]
    fn widget_visitors_get_unique_identities() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.toml"),
            "[webchat]\npublic_widget = true\nwidget_key = \"0123456789abcdef\"\n",
        )
        .unwrap();
        let a = widget_authenticate(dir.path(), "0123456789abcdef").unwrap();
        let b = widget_authenticate(dir.path(), "0123456789abcdef").unwrap();
        assert!(a.starts_with("widget-visitor:"));
        // Unique per connection ⇒ resume guard can never cross visitors.
        assert_ne!(a, b);
        assert_ne!(webchat_owner_tag(&a), webchat_owner_tag(&b));
    }
}

/// The `/交辦` event id of a WebChat frame: its client `msg_id`, when it is
/// a plain token (1–64 of `[A-Za-z0-9_-]`).
fn assign_event_id(msg_id: Option<&str>) -> Option<String> {
    msg_id
        .filter(|m| {
            !m.is_empty() && m.len() <= 64 && m.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
        .map(|m| format!("web:{m}"))
}

fn turn_admission_error(code: &str, session_id: &str, conv: Option<&str>, msg_id: &str) -> serde_json::Value {
    serde_json::json!({"type":"error", "code":code,
        "message":"Turn admission limit reached or duplicate message id",
        "request_id":msg_id, "session_id":session_id, "conv":conv, "msg_id":msg_id})
}

#[cfg(test)]
mod tests {
    mod thread {
        use super::*;
        include!("webchat/thread_tests.rs");
    }
    use super::*;

    #[test]
    fn chunk_wire_shape_backward_compatible() {
        let legacy = serde_json::json!({"type":"assistant_chunk", "content":"你好"});
        let parsed: ChatMessage = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(serde_json::to_value(parsed).unwrap(), legacy);
        let current = ChatMessage::AssistantChunk {
            content: "你好".into(), conv: Some("c".into()), seq: Some(12),
            block: Some(0), epoch: Some(0),
        };
        let value = serde_json::to_value(current).unwrap();
        assert_eq!(value, serde_json::json!({
            "type":"assistant_chunk", "content":"你好", "conv":"c", "seq":12,
            "block":0, "epoch":0,
        }));
        let parsed: ChatMessage = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(parsed).unwrap(), value);
        let reset = ChatMessage::AssistantStreamReset { conv: Some("c".into()), reason: "failed".into() };
        assert_eq!(serde_json::to_value(reset).unwrap(), serde_json::json!({
            "type":"assistant_stream_reset", "conv":"c", "reason":"failed",
        }));
    }
    use duduclaw_auth::{AccessLevel, JwtConfig, UserDb, UserRole, UserStatus};

    #[test]
    fn admission_errors_identify_the_rejected_turn() {
        for code in ["turn_limit", "duplicate_message"] {
            assert_eq!(turn_admission_error(code, "session", Some("conversation"), "message"),
                serde_json::json!({"type":"error", "code":code,
                    "message":"Turn admission limit reached or duplicate message id",
                    "request_id":"message", "session_id":"session", "conv":"conversation", "msg_id":"message"}));
        }
        assert!(turn_admission_error("turn_limit", "session", None, "message")["conv"].is_null());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn webchat_rollback_refuses_symlinked_parent() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().canonicalize().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("archive.txt");
        std::fs::write(&target, b"untouched").unwrap();
        std::os::unix::fs::symlink(outside.path(), home.join("attachments")).unwrap();
        rollback_owned_webchat_archives(&[home.join("attachments/archive.txt")]).await;
        assert_eq!(std::fs::read(target).unwrap(), b"untouched");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn revoked_credential_rolls_back_archives_before_blocking_final_reply() {
        let mut recovery = crate::handlers::live_context::SocketRecovery::default();
        let archive = tempfile::NamedTempFile::new().unwrap();
        let archive_path = archive.path().canonicalize().unwrap();
        assert!(!rollback_before_final_reply(crate::handlers::live_context::SocketValidity::Revoked,
            &mut recovery, std::slice::from_ref(&archive_path)).await);
        assert!(recovery.closed());
        assert!(!archive_path.exists());
    }

    #[tokio::test]
    async fn bound_outbound_archive_uses_socket_owner_and_preserves_delivery_fence() {
        let home = tempfile::tempdir().unwrap();
        let agent = home.path().join("agents/sales");
        std::fs::create_dir_all(&agent).unwrap();
        let source = agent.join("report.txt");
        std::fs::write(&source, "synthetic own reply").unwrap();
        let permit = || true;
        let staged = stage_owned_webchat_deliverable(
            "alice", source.to_str().unwrap(), &agent, home.path(), Some(&permit), crate::artifacts::ArtifactOrigin::Declared,
        ).await.unwrap();
        assert!(staged.archived);
        let records = || {
            std::fs::read_to_string(home.path().join("artifacts.jsonl"))
                .unwrap().lines()
                .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
                .collect::<Vec<_>>()
        };
        let rows = records();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["owner_user_id"], "alice");
        assert_eq!(rows[0]["channel"], "webchat");
        assert_eq!(rows[0]["origin"], "declared");

        stage_owned_webchat_deliverable(
            "widget-visitor:visitor", source.to_str().unwrap(), &agent, home.path(), Some(&permit), crate::artifacts::ArtifactOrigin::Declared,
        ).await.unwrap();
        assert!(records().last().unwrap().get("owner_user_id").is_none());
        let deny = || false;
        assert!(stage_owned_webchat_deliverable(
            "alice", source.to_str().unwrap(), &agent, home.path(), Some(&deny), crate::artifacts::ArtifactOrigin::Declared,
        ).await.is_err());
        assert_eq!(records().len(), 2);
    }

    /// Build an isolated in-temp-dir `UserDb` + a test `JwtConfig`.
    fn fixtures() -> (JwtConfig, UserDb, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = UserDb::new(&dir.path().join("users.db")).expect("user db");
        let jwt = JwtConfig::new(b"test-secret-key-for-webchat-auth-unit-tests");
        (jwt, db, dir)
    }

    /// Issue an access token for `user` with no agent bindings.
    fn token_for(db: &UserDb, jwt: &JwtConfig, user: &duduclaw_auth::User) -> String {
        let access: Vec<(String, AccessLevel)> = Vec::new();
        crate::auth_config::issue_test_access_token(db, jwt, user, &access)
    }

    #[test]
    fn authenticate_accepts_valid_active_user() {
        let (jwt, db, _dir) = fixtures();
        let user = db
            .create_user(
                "alice@example.com",
                "Alice",
                "pw-strong-123",
                UserRole::Employee,
            )
            .expect("create user");
        let token = token_for(&db, &jwt, &user);

        let result = authenticate_with(&jwt, &db, &token);
        assert_eq!(result, Ok((user.id.clone(), false)));
    }

    #[test]
    fn authenticate_rejects_garbage_token() {
        let (jwt, db, _dir) = fixtures();
        let result = authenticate_with(&jwt, &db, "not.a.jwt");
        assert!(result.is_err(), "garbage token must be rejected");
    }

    /// C1 fix (mirrors `server.rs::jwt_account_gate`): a `must_change_password`
    /// account is allowed to CONNECT — the flag rides along on the `Ok`
    /// tuple instead of refusing the handshake. `handle_chat_socket` is the
    /// layer that turns the flag into a guidance-only reply per turn (not
    /// unit-tested here — no live socket in this test module, see the
    /// module doc on `authenticate_with`).
    #[test]
    fn authenticate_allows_must_change_password_user_with_flag_set() {
        let (jwt, db, _dir) = fixtures();
        // The default admin is created with `must_change_password = true`.
        db.ensure_default_admin().expect("bootstrap admin");
        let admin = db
            .list_users()
            .expect("list users")
            .into_iter()
            .find(|u| u.email == "admin@local")
            .expect("admin row");
        assert!(admin.must_change_password, "precondition: flag set");

        let token = token_for(&db, &jwt, &admin);
        let result = authenticate_with(&jwt, &db, &token);
        assert_eq!(
            result,
            Ok((admin.id.clone(), true)),
            "a user pending a forced password change must still be allowed to \
             connect, with the flag surfaced so the caller can degrade to \
             guidance-only replies"
        );
    }

    // ── L1: per-agent routing protocol parsing ──────────────

    /// Extract `(content, session_id, agent)` from a parsed `UserMessage`,
    /// mirroring how the socket loop reads the frame. Panics on any other
    /// variant so a regression in the tag mapping is loud.
    fn parse_user_message(json: &str) -> (String, Option<String>, Option<String>) {
        match serde_json::from_str::<ChatMessage>(json).expect("parse user_message") {
            ChatMessage::UserMessage {
                content,
                session_id,
                agent,
                ..
            } => (content, session_id, agent),
            other => panic!("expected UserMessage, got {other:?}"),
        }
    }

    #[test]
    fn user_message_without_agent_parses_to_none() {
        // Byte-compatible legacy frame: no `agent` key at all.
        let (content, sid, agent) = parse_user_message(
            r#"{"type":"user_message","content":"hi","session_id":"webchat:x"}"#,
        );
        assert_eq!(content, "hi");
        assert_eq!(sid.as_deref(), Some("webchat:x"));
        assert_eq!(agent, None, "absent agent must deserialize to None");
    }

    #[test]
    fn user_message_with_agent_carries_id() {
        let (_content, _sid, agent) = parse_user_message(
            r#"{"type":"user_message","content":"hi","session_id":"webchat:x","agent":"sales-bot"}"#,
        );
        assert_eq!(agent.as_deref(), Some("sales-bot"));
    }

    #[test]
    fn user_message_with_null_agent_is_none() {
        // An explicit null (some clients send it) must behave like absence.
        let (_content, _sid, agent) = parse_user_message(
            r#"{"type":"user_message","content":"hi","session_id":"webchat:x","agent":null}"#,
        );
        assert_eq!(agent, None);
    }

    // ── Conversation-nonce attribution (misrouted-reply fix) ────────

    #[test]
    fn user_message_carries_conv_nonce() {
        // The frame parses the `conv` view/bucket token.
        let msg: ChatMessage = serde_json::from_str(
            r#"{"type":"user_message","content":"hi","session_id":"webchat:x","conv":"c-42"}"#,
        )
        .expect("parse");
        match msg {
            ChatMessage::UserMessage { conv, .. } => assert_eq!(conv.as_deref(), Some("c-42")),
            other => panic!("expected UserMessage, got {other:?}"),
        }
    }

    #[test]
    fn a_client_message_id_is_the_assign_event_only_when_plain() {
        let msg: ChatMessage = serde_json::from_str(
            r#"{"type":"user_message","content":"/交辦 @x y","session_id":"webchat:x","msg_id":"m-1a2b"}"#,
        )
        .expect("parse");
        match msg {
            ChatMessage::UserMessage { msg_id, .. } => {
                assert_eq!(assign_event_id(msg_id.as_deref()).as_deref(), Some("web:m-1a2b"))
            }
            other => panic!("expected UserMessage, got {other:?}"),
        }
        assert_eq!(assign_event_id(None), None);
        assert_eq!(assign_event_id(Some("")), None);
        assert_eq!(assign_event_id(Some("a b")), None);
        assert_eq!(assign_event_id(Some(&"x".repeat(65))), None);
    }

    #[test]
    fn user_message_without_conv_is_none() {
        // Legacy frame (no `conv`) → None → single-bucket byte-compatible path.
        let msg: ChatMessage = serde_json::from_str(
            r#"{"type":"user_message","content":"hi","session_id":"webchat:x"}"#,
        )
        .expect("parse");
        match msg {
            ChatMessage::UserMessage { conv, .. } => assert_eq!(conv, None),
            other => panic!("expected UserMessage, got {other:?}"),
        }
    }

    #[test]
    fn narration_frame_shape_widget_filter_and_optional_timeline_fields() {
        use crate::channel_reply::NarrationEvent;
        let mut event = NarrationEvent {
            id: "n2".into(), text: Some("我先列出資料夾裡的檔案。".into()),
            withheld: false, truncated: false, source: "claude_cli", ts_ms: 1_764_660_000_123,
        };
        let frame = narration_frame(event.clone(), Some(7), Some("c1".into()), false).unwrap();
        let json = serde_json::to_value(frame).unwrap();
        assert_eq!(json, serde_json::json!({
            "type":"narration", "seq":7, "id":"n2", "text":"我先列出資料夾裡的檔案。",
            "withheld":false, "ts":1_764_660_000_123u64, "conv":"c1",
        }));
        assert!(narration_frame(event.clone(), Some(7), None, true).is_none());
        event.text = None;
        event.truncated = true;
        let truncated = serde_json::to_value(narration_frame(event.clone(), Some(8), None, false).unwrap()).unwrap();
        assert_eq!(truncated, serde_json::json!({
            "type":"narration", "seq":8, "id":"n2", "withheld":false,
            "truncated":true, "ts":1_764_660_000_123u64,
        }));
        event.text = Some("must be hidden".into());
        event.truncated = false;
        event.withheld = true;
        let withheld = serde_json::to_value(narration_frame(event, None, None, false).unwrap()).unwrap();
        assert_eq!(withheld, serde_json::json!({
            "type":"narration", "id":"n2", "withheld":true, "ts":1_764_660_000_123u64,
        }));
        for wire in [
            serde_json::json!({"type":"step", "phase":"start", "tool":"Read", "depth":0, "ts":1}),
            serde_json::json!({"type":"thinking", "phase":"start", "block":"t0", "kind":"summary"}),
            serde_json::json!({"type":"assistant_done", "content":"done", "tokens_used":0}),
        ] {
            let legacy: ChatMessage = serde_json::from_value(wire.clone()).unwrap();
            assert_eq!(serde_json::to_value(legacy).unwrap(), wire);
        }
        let step = ChatMessage::Step {
            seq: Some(8), phase: "start".into(), tool: "Bash".into(),
            summary: Some("ls -la".into()), depth: 0, ts: 1_764_660_000_140,
            conv: Some("c1".into()),
        };
        assert_eq!(serde_json::to_value(step).unwrap(), serde_json::json!({
            "type":"step", "seq":8, "phase":"start", "tool":"Bash", "summary":"ls -la",
            "depth":0, "ts":1_764_660_000_140u64, "conv":"c1",
        }));
        let mut thinking = thinking_frame(crate::thinking::ThinkingEvent::new(
            "t3", crate::thinking::ThinkingPhase::Start, crate::thinking::ThinkingKind::Summary, "test",
        ), None, false).unwrap();
        if let ChatMessage::Thinking { seq, .. } = &mut thinking { *seq = Some(9); }
        assert_eq!(serde_json::to_value(thinking).unwrap(), serde_json::json!({
            "type":"thinking", "seq":9, "phase":"start", "block":"t3", "kind":"summary",
        }));
    }

    #[test]
    fn thinking_frame_shape_and_widget_visitors_get_nothing() {
        use crate::thinking::{ThinkingEvent, ThinkingKind, ThinkingPhase};
        let ev = ThinkingEvent {
            text: Some("正在比對兩份報表".into()),
            line: Some("正在比對兩份報表".into()),
            started_at: Some(1_729_500_000_123),
            duration_ms: Some(8_123),
            tokens: Some(1_240),
            ..ThinkingEvent::new("t0", ThinkingPhase::End, ThinkingKind::Summary, "claude_cli")
        };
        let frame = thinking_frame(ev.clone(), Some("c1".into()), false).unwrap();
        let json: serde_json::Value = serde_json::to_value(&frame).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "type": "thinking", "phase": "end", "block": "t0", "kind": "summary",
                "text": "正在比對兩份報表", "line": "正在比對兩份報表",
                "started_at": 1_729_500_000_123u64, "duration_ms": 8_123, "tokens": 1_240,
                "conv": "c1"
            })
        );
        // Optional fields stay off the wire; flags appear only when set.
        let bare = ThinkingEvent {
            raw_needs_redaction: true,
            truncated: true,
            ..ThinkingEvent::new("t1", ThinkingPhase::Start, ThinkingKind::Raw, "openai_compat")
        };
        let json = serde_json::to_value(thinking_frame(bare, None, false).unwrap()).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "type": "thinking", "phase": "start", "block": "t1", "kind": "raw",
                "truncated": true, "raw_needs_redaction": true
            })
        );
        // Public-widget visitors: no frame at all, not even timing.
        assert!(thinking_frame(ev, Some("c1".into()), true).is_none());
        assert!(is_widget_visitor("widget-visitor:1234"));
        assert!(!is_widget_visitor("alice"));
        assert!(!is_widget_visitor("alice-widget-visitor:1"));
    }

    #[test]
    fn card_frame_carries_only_kind_and_id() {
        for kind in [CardKind::Approval, CardKind::Task] {
            let card = CardRef {
                kind,
                id: "card-1".into(),
                at: "2026-12-02T08:00:00Z".parse().unwrap(),
            };
            let frame = ChatMessage::Card { conv: "c-42".into(), card: card.clone() };
            let value = serde_json::to_value(&frame).unwrap();
            // The timestamp is reference metadata, never a content snapshot.
            assert_eq!(value, serde_json::json!({
                "type": "card", "conv": "c-42",
                "card": { "kind": card.kind, "id": "card-1", "at": "2026-12-02T08:00:00Z" },
            }));
            let decoded: ChatMessage = serde_json::from_value(value).unwrap();
            assert!(matches!(decoded, ChatMessage::Card { conv, card: actual }
                if conv == "c-42" && actual == card));
        }
        assert!(serde_json::from_value::<CardRef>(serde_json::json!({
            "kind": "unknown", "id": "card-1", "at": "2026-12-02T08:00:00Z",
        })).is_err());
    }

    #[test]
    fn assistant_done_cards_optional() {
        // Older servers omit cards, and older readers ignore the new field.
        let legacy = serde_json::json!({
            "type": "assistant_done", "content": "done", "tokens_used": 0,
            "task": { "id": "task-1", "agent": "finance" },
        });
        let mut done: ChatMessage = serde_json::from_value(legacy.clone()).unwrap();
        let without = serde_json::to_value(&done).unwrap();
        assert!(without.get("cards").is_none());
        assert_eq!(without["task"], legacy["task"]);
        if let ChatMessage::AssistantDone { cards, .. } = &mut done {
            *cards = Some(vec![CardRef {
                kind: CardKind::Task,
                id: "task-1".into(),
                at: "2026-12-02T08:00:00Z".parse().unwrap(),
            }]);
        } else {
            panic!("expected assistant_done");
        }
        let value = serde_json::to_value(&done).unwrap();
        assert_eq!(value["cards"], serde_json::json!([
            { "kind": "task", "id": "task-1", "at": "2026-12-02T08:00:00Z" },
        ]));
        #[derive(Deserialize)]
        struct LegacyDone { content: String, tokens_used: u32, task: Option<serde_json::Value> }
        let old: LegacyDone = serde_json::from_value(value).unwrap();
        assert_eq!(old.content, "done");
        assert_eq!(old.tokens_used, 0);
        assert_eq!(old.task, Some(legacy["task"].clone()));
    }

    #[test]
    fn assistant_done_echoes_conv_and_skips_when_absent() {
        // With a nonce, the wire carries `conv` so the browser can attribute the
        // reply to the originating conversation.
        let with = ChatMessage::AssistantDone {
            process: None,
            content: "done".into(),
            tokens_used: 3,
            conv: Some("c-42".into()),
            model: Some("claude-sonnet-4-6".into()),
            artifact: None,
            agent: Some("finance".into()),
            agent_name: Some("財務小幫手".into()),
            citations: None,
            thinking: Some(crate::thinking::DoneMeta {
                tokens: Some(1240),
                blocks: 1,
                kinds: vec!["summary".into()],
            }),
            task: None,
            cards: None,
        };
        let json = serde_json::to_string(&with).expect("serialize");
        assert!(
            json.contains(r#""conv":"c-42""#),
            "conv must be on the wire: {json}"
        );
        assert!(
            json.contains(r#""model":"claude-sonnet-4-6""#),
            "actual model must be on the wire: {json}"
        );
        assert!(
            json.contains(r#""agent":"finance""#) && json.contains("財務小幫手"),
            "the answering employee must be on the wire: {json}"
        );
        assert!(
            json.contains(r#""thinking":{"tokens":1240,"blocks":1,"kinds":["summary"]}"#),
            "thinking summary must be on the wire: {json}"
        );

        // Without a nonce, `conv` is omitted entirely (old-client compatible).
        let without = ChatMessage::AssistantDone {
            process: None,
            content: "done".into(),
            tokens_used: 3,
            conv: None,
            model: None,
            artifact: None,
            agent: None,
            agent_name: None,
            citations: None,
            thinking: None,
            task: None,
            cards: None,
        };
        let json = serde_json::to_string(&without).expect("serialize");
        assert!(
            !json.contains("conv"),
            "absent conv must not serialize: {json}"
        );
        assert!(
            !json.contains("model"),
            "absent model must not serialize: {json}"
        );
        assert!(
            !json.contains("artifact"),
            "absent artifact must not serialize: {json}"
        );
        assert!(
            !json.contains("thinking"),
            "absent thinking must not serialize: {json}"
        );
        assert!(
            !json.contains("citations"),
            "absent citations must not serialize: {json}"
        );
    }

    #[test]
    fn assistant_done_carries_knowledge_citations() {
        let done = ChatMessage::AssistantDone {
            process: None,
            content: "滿一年給七日[1]".into(),
            tokens_used: 3,
            conv: None,
            model: None,
            artifact: None,
            agent: None,
            agent_name: None,
            citations: Some(vec![duduclaw_knowledge::cite::CitationRef {
                n: 1,
                chunk_id: 42,
                source_id: "src_a".into(),
                title: "員工手冊.pdf".into(),
                locator: "第 3 頁".into(),
                excerpt: "特休假依年資計算".into(),
            }]),
            thinking: None,
            task: None,
            cards: None,
        };
        let v: serde_json::Value = serde_json::to_value(&done).expect("serialize");
        assert_eq!(v["type"], "assistant_done");
        assert_eq!(v["citations"][0]["n"], 1);
        assert_eq!(v["citations"][0]["chunk_id"], 42);
        assert_eq!(v["citations"][0]["locator"], "第 3 頁");
    }

    #[test]
    fn assistant_done_carries_artifact_when_o4_marker_maps_to_one() {
        // O-4→O-3: when `channel_reply::build_reply_*_with_artifact` maps a
        // pending-op marker to an O-3 chat-artifact, it rides the wire as a
        // plain JSON value on this frame — no new envelope, no separate frame.
        let artifact = serde_json::json!({
            "type": "confirm_action",
            "payload": { "action": "restart" },
        });
        let done = ChatMessage::AssistantDone {
            process: None,
            content: "「電源操作（重開機／關機）」會變更這台機器的狀態，請先確認：要執行嗎？"
                .into(),
            tokens_used: 12,
            conv: None,
            model: None,
            artifact: Some(artifact.clone()),
            agent: None,
            agent_name: None,
            citations: None,
            thinking: None,
            task: None,
            cards: None,
        };
        let json = serde_json::to_string(&done).expect("serialize");
        assert!(
            json.contains(r#""artifact":{"payload":{"action":"restart"},"type":"confirm_action"}"#)
                || json.contains(
                    r#""artifact":{"type":"confirm_action","payload":{"action":"restart"}}"#
                ),
            "artifact must serialize as a plain JSON value on the wire: {json}"
        );
        // The tag itself must never appear on the wire — only WebChat's own
        // `strip_operator_pending_marker` call guarantees that in production,
        // but this test locks the frame's own contract: `content` here is
        // already-stripped human text, exactly what production sends.
        assert!(!json.contains("system_operator_pending"));
    }

    #[test]
    fn sanitize_conv_nonce_keeps_safe_chars() {
        assert_eq!(
            sanitize_conv_nonce(Some("c-42_AbZ")).as_deref(),
            Some("c-42_AbZ")
        );
    }

    #[test]
    fn sanitize_conv_nonce_strips_separators_and_garbage() {
        // `:` / `#` (session-id separators) and other punctuation are removed so
        // a client can never inject extra bucket structure or break the id.
        assert_eq!(
            sanitize_conv_nonce(Some("a:b#c/d e")).as_deref(),
            Some("abcde")
        );
    }

    #[test]
    fn sanitize_conv_nonce_rejects_empty_and_pure_garbage() {
        assert_eq!(sanitize_conv_nonce(None), None);
        assert_eq!(sanitize_conv_nonce(Some("")), None);
        assert_eq!(sanitize_conv_nonce(Some("   ")), None);
        assert_eq!(sanitize_conv_nonce(Some("::##")), None);
    }

    #[test]
    fn sanitize_conv_nonce_caps_length() {
        let long = "a".repeat(200);
        assert_eq!(sanitize_conv_nonce(Some(&long)).map(|s| s.len()), Some(64));
    }

    #[test]
    fn conv_bucket_id_is_distinct_per_conversation_and_owned() {
        // Two conversations compose distinct buckets. Resume ownership uses the
        // authenticated owner tag, not the connection suffix, so the same
        // owner can resume either bucket from a replacement connection.
        let connection = "webchat:webchat:127.0.0.1:00c7766f";
        let a = format!(
            "{connection}#conv:{}",
            sanitize_conv_nonce(Some("A1")).unwrap()
        );
        let b = format!(
            "{connection}#conv:{}",
            sanitize_conv_nonce(Some("B2")).unwrap()
        );
        assert_ne!(a, b, "distinct conversations → distinct session buckets");
        assert!(owns_webchat_session(&a, "127.0.0.1"));
        assert!(owns_webchat_session(&b, "127.0.0.1"));
        assert!(!owns_webchat_session(&a, "another-owner"));
        assert_eq!(
            a.split(':').next(),
            Some("webchat"),
            "channel prefix preserved"
        );
    }

    #[test]
    fn per_agent_session_suffix_preserves_channel_prefix() {
        // The suffix used for session isolation must keep "webchat" as the
        // first `:`-delimited segment so the access gate still classifies it.
        let base = "webchat:peer:abcd";
        let suffixed = format!("{base}#agent:sales-bot");
        assert_eq!(suffixed.split(':').next(), Some("webchat"));
        assert_ne!(suffixed, base, "distinct agents get distinct session ids");
    }

    #[test]
    fn compose_session_id_differs_per_conv_nonce() {
        // The `-p` fresh-spawn isolation guarantee: same connection, same agent,
        // two different conversation nonces MUST produce different session ids so
        // their `get_messages(session_id)` history buckets never mix.
        let base = "webchat:webchat:127.0.0.1:00c7766f";
        let a = compose_session_id(base, Some("sales-bot"), Some("A1"));
        let b = compose_session_id(base, Some("sales-bot"), Some("B2"));
        assert_ne!(a, b, "distinct conv nonce → distinct session bucket");
        assert_eq!(
            a,
            "webchat:webchat:127.0.0.1:00c7766f#agent:sales-bot#conv:A1"
        );
    }

    #[test]
    fn compose_session_id_is_stable_for_same_conv() {
        // Same inputs → byte-identical id (deterministic history bucket across
        // turns of one conversation).
        let base = "webchat:x";
        let first = compose_session_id(base, Some("bot"), Some("c-42"));
        let second = compose_session_id(base, Some("bot"), Some("c-42"));
        assert_eq!(first, second);
    }

    #[test]
    fn compose_session_id_absent_nonce_is_single_bucket() {
        // No nonce → byte-compatible with clients that don't send one. No `#conv`
        // segment appended.
        let base = "webchat:x";
        assert_eq!(compose_session_id(base, None, None), "webchat:x");
        assert_eq!(
            compose_session_id(base, Some("bot"), None),
            "webchat:x#agent:bot"
        );
        assert!(!compose_session_id(base, Some("bot"), None).contains("#conv:"));
    }

    #[test]
    fn compose_session_id_preserves_channel_prefix() {
        // Channel prefix (before the first `:`) must stay "webchat" so the access
        // gate still classifies the session.
        let composed = compose_session_id("webchat:peer:abcd", Some("bot"), Some("c1"));
        assert_eq!(composed.split(':').next(), Some("webchat"));
    }

    #[test]
    fn authenticate_rejects_suspended_user() {
        let (jwt, db, _dir) = fixtures();
        let user = db
            .create_user(
                "bob@example.com",
                "Bob",
                "pw-strong-123",
                UserRole::Employee,
            )
            .expect("create user");
        // Token is issued while active, then the account is suspended — mirrors
        // an operator disabling a user whose JWT is still unexpired.
        let token = token_for(&db, &jwt, &user);
        db.set_user_status(&user.id, UserStatus::Suspended)
            .expect("suspend user");

        let result = authenticate_with(&jwt, &db, &token);
        assert!(result.is_err(), "suspended user must be rejected");
    }

    // ── C-ACL (P0-S1, 2026-08 audit): explicit-agent selection ACL ─────────
    //
    // These target the pure decision layer (`acl_allows_agent` /
    // `resolve_agent_acl` / `load_acl_snapshot`) rather than the socket loop
    // itself, per the same rationale as `authenticate_with` above: no live
    // WebSocket needed to exercise the actual security decision.

    fn snapshot(role: UserRole, bound: &[&str]) -> AclSnapshot {
        let home = tempfile::tempdir().unwrap();
        AclSnapshot {
            edition: crate::team_edition::snapshot(home.path()).unwrap(),
            access: std::sync::Arc::new(duduclaw_auth::EffectiveAccess {
                user_id: "u-test".into(),
                role,
                direct: bound
                    .iter()
                    .map(|s| (s.to_string(), AccessLevel::Viewer))
                    .collect(),
                team: Default::default(),
                generation: 1,
            }),
        }
    }

    #[test]
    fn acl_denies_non_admin_without_a_binding() {
        let snap = snapshot(UserRole::Employee, &["sales-bot"]);
        assert!(!acl_allows_agent(&snap, "other-agent"));
    }

    #[test]
    fn acl_allows_non_admin_with_a_binding() {
        let snap = snapshot(UserRole::Employee, &["sales-bot"]);
        assert!(acl_allows_agent(&snap, "sales-bot"));
    }

    #[test]
    fn acl_allows_admin_regardless_of_bindings() {
        let snap = snapshot(UserRole::Admin, &[]);
        assert!(acl_allows_agent(&snap, "any-agent"));
    }

    #[test]
    fn acl_manager_is_not_admin_and_still_needs_a_binding() {
        // Manager sits below Admin in `UserRole::level()` — same rule as
        // Employee applies; only Admin is unconditional.
        let snap = snapshot(UserRole::Manager, &["ops-bot"]);
        assert!(acl_allows_agent(&snap, "ops-bot"));
        assert!(!acl_allows_agent(&snap, "finance-bot"));
    }

    // ── C-ACL resume gap (P0-S2, 2026-08 audit follow-up) ──────────────────
    //
    // Wave one (`acl_allows_agent`) only gated an EXPLICIT `agent` field on a
    // `user_message`; resuming a stored session adopted its stored agent
    // straight from `SessionManager` with no re-check. These tests target
    // the extracted pure criterion (`resume_needs_acl_check`) and compose it
    // with the already-covered `acl_allows_agent` predicate to document the
    // exact resume-turn decision the socket loop now makes — the socket loop
    // itself is not exercised (same rationale as the P0-S1 section above).

    #[test]
    fn resume_needs_check_denies_when_binding_was_revoked() {
        // Session was stored while the user was bound to "sales-bot"; the
        // binding has since been removed (`bound` no longer contains it).
        let snap = snapshot(UserRole::Employee, &["other-bot"]);
        let default_agent = "main-agent";
        let stored_agent = "sales-bot";

        assert!(resume_needs_acl_check(stored_agent, default_agent));
        assert!(
            !acl_allows_agent(&snap, stored_agent),
            "resume must deny once the binding is gone"
        );
    }

    #[test]
    fn resume_needs_check_allows_when_still_bound() {
        let snap = snapshot(UserRole::Employee, &["sales-bot"]);
        let default_agent = "main-agent";
        let stored_agent = "sales-bot";

        assert!(resume_needs_acl_check(stored_agent, default_agent));
        assert!(
            acl_allows_agent(&snap, stored_agent),
            "resume must pass while the binding still holds"
        );
    }

    #[test]
    fn resume_needs_check_allows_admin_regardless_of_bindings() {
        let snap = snapshot(UserRole::Admin, &[]);
        let default_agent = "main-agent";
        let stored_agent = "sales-bot";

        assert!(resume_needs_acl_check(stored_agent, default_agent));
        assert!(
            acl_allows_agent(&snap, stored_agent),
            "admin must resume into any stored agent unconditionally"
        );
    }

    #[test]
    fn resume_needs_check_is_false_for_the_default_agent_session() {
        // The main/default-agent resume path is wave one's byte-compatible
        // scope and must never be gated here, even for a user with zero
        // bindings — this is the "default agent path unaffected" guarantee.
        let default_agent = "main-agent";
        assert!(!resume_needs_acl_check(default_agent, default_agent));

        // Sanity: a snapshot that would deny every non-default agent must
        // still be irrelevant to the default-agent branch, since the gate
        // short-circuits on `resume_needs_acl_check` before ever consulting
        // the ACL snapshot (mirrors the `if resume_needs_acl_check(..) &&
        // !agent_access_allowed(..)` short-circuit at the real call site).
        let snap = snapshot(UserRole::Employee, &[]);
        assert!(
            !resume_needs_acl_check(default_agent, default_agent)
                || acl_allows_agent(&snap, default_agent),
            "default agent session must resume regardless of ACL state"
        );
    }

    #[test]
    fn resume_needs_check_is_symmetric_on_agent_identity_not_string_shape() {
        // Different agent ids, even ones that share a default-agent-like
        // name pattern, must still be recognised as non-default (exact
        // string equality — no prefix/substring shortcut).
        assert!(resume_needs_acl_check("main-agent-2", "main-agent"));
        assert!(!resume_needs_acl_check("main-agent", "main-agent"));
    }

    #[test]
    fn resolve_agent_acl_denies_on_lookup_failure() {
        // Fail-closed: a DB error / unreachable auth service must deny, never
        // fall through to "allow".
        let lookup: Result<AclSnapshot, String> = Err("auth service unavailable".to_string());
        assert!(!resolve_agent_acl(&lookup, "any-agent"));
    }

    #[test]
    fn resolve_agent_acl_matches_acl_allows_agent_on_success() {
        let lookup: Result<AclSnapshot, String> = Ok(snapshot(UserRole::Employee, &["sales-bot"]));
        assert!(resolve_agent_acl(&lookup, "sales-bot"));
        assert!(!resolve_agent_acl(&lookup, "other-agent"));
    }

    #[test]
    fn load_acl_snapshot_fails_closed_for_unknown_user() {
        let (_jwt, db, _dir) = fixtures();
        // Mirrors a widget-visitor id or a user deleted mid-session — neither
        // is a row `get_user` can find, and that must deny rather than
        // silently defaulting to some permissive shape.
        let result = load_acl_snapshot(_dir.path(), &db, "no-such-user-id", None);
        assert!(result.is_err(), "an unknown user id must fail closed");
    }

    #[test]
    fn load_acl_snapshot_reflects_role_and_bindings() {
        let (_jwt, db, _dir) = fixtures();
        let user = db
            .create_user(
                "carol@example.com",
                "Carol",
                "pw-strong-123",
                UserRole::Employee,
            )
            .expect("create user");
        db.bind_agent(&user.id, "sales-bot", AccessLevel::Viewer)
            .expect("bind agent");

        let snap = load_acl_snapshot(_dir.path(), &db, &user.id, None).expect("lookup should succeed");
        assert_eq!(snap.role(), UserRole::Employee);
        assert!(acl_allows_agent(&snap, "sales-bot"));
        assert!(!acl_allows_agent(&snap, "other-bot"));
        assert_eq!(snap.generation(), db.acl_generation().unwrap());
    }

    /// PR-B (team callable): a Manager may select an employee bound to a
    /// report two levels down, never a peer's; clearing the middle manager's
    /// line takes the grant away at the next generation.
    #[test]
    fn load_acl_snapshot_includes_team_grants_and_follows_the_org() {
        let (_jwt, db, _dir) = fixtures();
        let mk = |email: &str, role| {
            db.create_user(email, email, "pw-strong-123", role)
                .expect("create user")
                .id
        };
        let mgr = mk("mgr@example.com", UserRole::Manager);
        let lead = mk("lead@example.com", UserRole::Manager);
        let emp1 = mk("emp1@example.com", UserRole::Employee);
        let other = mk("other@example.com", UserRole::Employee);
        db.set_manager(&lead, Some(&mgr)).unwrap();
        db.set_manager(&emp1, Some(&lead)).unwrap();
        db.bind_agent(&emp1, "sales", AccessLevel::Owner).unwrap();
        db.bind_agent(&other, "finance", AccessLevel::Owner).unwrap();

        // Personal edition (nothing recorded, or a downgrade): no team.
        let snap = load_acl_snapshot(_dir.path(), &db, &mgr, None).unwrap();
        assert!(!acl_allows_agent(&snap, "sales"), "personal edition ignores team grants");
        crate::team_edition::record(_dir.path(), duduclaw_core::EditionProfile::Enterprise);
        let snap = load_acl_snapshot(_dir.path(), &db, &mgr, None).unwrap();
        assert!(acl_allows_agent(&snap, "sales"), "a report's employee");
        assert!(!acl_allows_agent(&snap, "finance"), "a peer's employee");
        let before = snap.generation();

        db.set_manager(&lead, None).unwrap();
        let snap = load_acl_snapshot(_dir.path(), &db, &mgr, None).unwrap();
        assert!(snap.generation() > before);
        assert!(!acl_allows_agent(&snap, "sales"), "the line was cut");
    }

    #[test]
    fn inactive_account_snapshot_calls_nothing_and_carries_the_generation() {
        let (_jwt, db, _dir) = fixtures();
        let user = db
            .create_user("sus@example.com", "Sus", "pw-strong-123", UserRole::Admin)
            .unwrap();
        db.bind_agent(&user.id, "sales-bot", AccessLevel::Owner).unwrap();
        db.set_user_status(&user.id, duduclaw_auth::UserStatus::Suspended)
            .unwrap();
        let snap = load_acl_snapshot(_dir.path(), &db, &user.id, Some(42)).unwrap();
        assert_eq!(snap.role(), UserRole::Employee, "never Admin once suspended");
        assert!(!acl_allows_agent(&snap, "sales-bot"));
        assert_eq!(snap.generation(), 42);
    }

    /// v1.68.0: WebChat admin-gated commands — Admin accounts only; managers,
    /// employees, unknown ids and public-widget visitors are refused.
    #[test]
    fn webchat_command_admin_only_for_active_admin_accounts() {
        let (_jwt, db, _dir) = fixtures();
        let admin = db
            .create_user("ad@example.com", "Ad", "pw-strong-123", UserRole::Admin)
            .unwrap();
        let manager = db
            .create_user("mg@example.com", "Mg", "pw-strong-123", UserRole::Manager)
            .unwrap();
        let employee = db
            .create_user("em@example.com", "Em", "pw-strong-123", UserRole::Employee)
            .unwrap();
        assert!(webchat_command_admin(&db, &admin.id));
        assert!(!webchat_command_admin(&db, &manager.id));
        assert!(!webchat_command_admin(&db, &employee.id));
        assert!(!webchat_command_admin(&db, "no-such-user"));
        assert!(!webchat_command_admin(&db, "widget-visitor:1234"));
    }

    /// A real widget-authenticated identity is never an admin, even when its
    /// id would otherwise be looked up.
    #[test]
    fn webchat_widget_visitor_is_never_admin() {
        let (_jwt, db, _dir) = fixtures();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.toml"),
            "[webchat]\npublic_widget = true\nwidget_key = \"0123456789abcdef\"\n",
        )
        .unwrap();
        let visitor = widget_authenticate(dir.path(), "0123456789abcdef").unwrap();
        assert!(!webchat_command_admin(&db, &visitor));
    }

    #[test]
    fn load_acl_snapshot_admin_role_is_carried_through() {
        let (_jwt, db, _dir) = fixtures();
        let admin = db
            .create_user("dana@example.com", "Dana", "pw-strong-123", UserRole::Admin)
            .expect("create user");

        let snap = load_acl_snapshot(_dir.path(), &db, &admin.id, None).expect("lookup should succeed");
        assert_eq!(snap.role(), UserRole::Admin);
        // Admin needs no bindings — `acl_allows_agent` short-circuits on role.
        assert!(acl_allows_agent(&snap, "literally-any-agent"));
    }

    // ── ChatMessage::Error `code` field (P0-S1 wire-format addition) ───────

    #[test]
    fn error_helper_omits_code_on_the_wire() {
        let msg = ChatMessage::error("plain error");
        let json = serde_json::to_string(&msg).expect("serialize");
        assert!(json.contains(r#""message":"plain error""#));
        assert!(
            !json.contains("\"code\""),
            "absent code must not serialize: {json}"
        );
    }

    #[test]
    fn error_coded_helper_carries_code_on_the_wire() {
        let msg = ChatMessage::error_coded(
            "你沒有與此 AI 員工對話的權限，請聯絡管理員",
            "agent_forbidden",
        );
        let json = serde_json::to_string(&msg).expect("serialize");
        assert!(json.contains(r#""code":"agent_forbidden""#), "{json}");
    }
}

#[cfg(test)]
mod mfa_tests {
    use super::*;
    #[test]
    fn remembered_webchat_rejects_revoked_family_at_connect_and_during_personal_socket() {
        let home=tempfile::tempdir().unwrap();
        let db=UserDb::new(&home.path().join("users.db")).unwrap();
        let user=db.create_user("remember-chat@example.test","Chat","password-test",duduclaw_auth::UserRole::Admin).unwrap();
        let jwt=JwtConfig::new(b"remember-webchat-long-enough-test-secret");
        let now=chrono::Utc::now().timestamp();
        let session=uuid::Uuid::new_v4().to_string();
        let (token,_,_)=db.remember_create(&user.id,0,&session,"Browser",None,180,now,false,
            |user,access,id|jwt.issue_access_token_in_session(user,access,Some(id))).unwrap();
        let claims=jwt.verify_access_token(&token).unwrap();
        let ctx=duduclaw_auth::UserContext::from_claims(&claims,false).unwrap();
        std::fs::write(home.path().join("config.toml"), "[auth]\nmfa_enforced = false\n").unwrap();
        crate::mfa::reload_policy(home.path());
        crate::team_edition::record(home.path(),duduclaw_core::EditionProfile::Personal);
        assert!(authenticate_with(&jwt,&db,&token).is_ok());
        assert!(webchat_credential_valid(home.path(),&db,&claims,&ctx,claims.exp));
        assert!(webchat_credential_valid(home.path(),&db,&claims,&ctx,claims.iat+86399));
        assert!(!webchat_credential_valid(home.path(),&db,&claims,&ctx,claims.iat+86400));
        assert_eq!(webchat_credential_expiry(home.path(), &claims).unwrap(), Some(claims.iat + 86400));
        db.remember_revoke(&user.id,Some(&session)).unwrap();
        assert!(authenticate_with(&jwt,&db,&token).is_err());
        assert!(!webchat_credential_valid(home.path(),&db,&claims,&ctx,claims.iat));
        assert!(!webchat_credential_valid(home.path(),&db,&claims,&ctx,claims.exp));
    }
    #[test]
    fn webchat_mfa_rechecks_expiry_epoch_and_preserves_legacy_off() {
        let home=tempfile::tempdir().unwrap();
        let db=UserDb::new(&home.path().join("users.db")).unwrap();
        let user=db.create_user("chat@example.com","Chat","password-test",duduclaw_auth::UserRole::Admin).unwrap();
        let jwt=JwtConfig::new(b"webchat-mfa-long-enough-test-secret");
        let token=crate::auth_config::issue_test_access_token(&db,&jwt,&user,&[]);
        let mut claims=jwt.verify_access_token(&token).unwrap();
        let cache=crate::handlers::live_context::LiveContextCache::default();
        let ctx=duduclaw_auth::UserContext::from_claims(&claims,false).unwrap();
        let live=crate::handlers::live_context::resolve_socket_context(&db,&cache,&ctx,true).unwrap();
        crate::team_edition::record(home.path(),duduclaw_core::EditionProfile::Enterprise);
        std::fs::write(home.path().join("config.toml"),"[auth]\nmfa_enforced=false").unwrap();
        crate::mfa::reload_policy(home.path());
        assert!(webchat_credential_valid(home.path(),&db,&claims,&live,claims.exp));
        std::fs::write(home.path().join("config.toml"),"[auth]\nmfa_enforced=true").unwrap();
        crate::mfa::reload_policy(home.path());
        assert!(webchat_credential_valid(home.path(),&db,&claims,&live,claims.exp-1));
        assert!(!webchat_credential_valid(home.path(),&db,&claims,&live,claims.exp));
        crate::team_edition::record(home.path(),duduclaw_core::EditionProfile::Personal);
        assert!(webchat_credential_valid(home.path(),&db,&claims,&live,claims.exp-1));
        assert!(!webchat_credential_valid(home.path(),&db,&claims,&live,claims.exp));
        claims.credential_epoch+=1;
        assert!(!webchat_credential_valid(home.path(),&db,&claims,&live,0));
        db.mfa_operator_reset(&user.email).unwrap();
        // Heartbeat bypasses the short socket cache and observes retirement.
        assert!(crate::handlers::live_context::resolve_socket_context(&db,&cache,&ctx,true).is_err());
    }
}
