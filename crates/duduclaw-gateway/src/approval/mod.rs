//! One persisted broker for human approvals and typed questions.
//!
//! Legacy requests remain domain-owned and cannot gain resume authority.
//! New bound approvals carry immutable identity, task, payload and policy
//! snapshots; explicit inbound IDs resolve them. A question stores answer
//! data and never grants execution. Computer Use captures an exact live
//! account/conversation target and requires fresh observation after restart.
//!
//! Approval is permission, not a provider receipt. Registered callers use
//! the durable operation ledger's lease and fence immediately before side
//! effects. Unknown execution outcomes require operator reconciliation and
//! are never replayed automatically. Decision and execution CAS recheck TTL.

pub(crate) mod decider_display;

/// Channels supported by the bound in-chat decision sender/parser.
pub fn supports_text_decisions(channel: &str) -> bool {
    matches!(channel, "telegram" | "discord" | "slack" | "line" | "googlechat")
}

pub fn pending_confirmation_hint(in_chat: bool) -> &'static str {
    if in_chat {
        "需要核准的項目請依核准卡的權限與指示操作，文字決定須附完整編號；聊天中的一般答覆不代表工具已成功。\n"
    } else {
        "需要核准的項目須由管理員在儀表板確認；在這個聊天室回覆「確認」不會核准，也不會寄出。\n"
    }
}

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Mutex;
use tracing::{debug, info, warn};

fn verify_live_io() -> Result<(), String> {
    duduclaw_mcp_boundary::io_authority::verify_before_io().map_err(|e| e.to_string())
}

pub(crate) fn begin_live_write(conn: &mut Connection) -> Result<rusqlite::Transaction<'_>, String> {
    verify_live_io()?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
    verify_live_io()?;
    Ok(tx)
}

pub(crate) fn commit_live_write(tx: rusqlite::Transaction<'_>) -> Result<(), String> {
    verify_live_io()?;
    tx.commit().map_err(|e| e.to_string())
}

// ── Constants ───────────────────────────────────────────────

/// Default TTL when a caller does not specify one. 1 hour.
pub const DEFAULT_TTL_SECONDS: i64 = 3600;

/// Max chars of `summary` rendered into a channel message (CJK-safe via
/// `truncate_chars`, never raw byte slicing).
const CHANNEL_SUMMARY_MAX_CHARS: usize = 500;

/// `decided_by` marker used when the TTL expiry path denies an approval.
pub const DECIDED_BY_TTL: &str = "system:ttl";

/// WP20: fraction of the TTL that must elapse before the "still waiting, about
/// to auto-deny" reminder is pushed (⅔ ⇒ the nudge lands with a third of the
/// window left).
pub const REMIND_AT_FRACTION: f64 = 2.0 / 3.0;

/// WP20: shortest TTL that earns a reminder. Below this, the nudge and the
/// auto-denial would land within seconds of each other — two notifications for
/// one non-event, and the human has no realistic window to act on the first.
/// Short-TTL approvals rely on the initial push alone.
pub const REMIND_MIN_TTL_SECONDS: i64 = 120;

/// WP20: `action_kind`s that own their channel notification already and must
/// NOT receive the generic pending-approval push (it would double-notify with
/// a second, conflicting set of buttons). `goal_kickoff` is pushed by
/// `goal_notify::notify_goal_kickoff` with its own retry bookkeeping.
/// P2-A M-3: kinds that never get the generic "about to auto-deny"
/// reminder: a responsibility question (its notice goes through the
/// responsibility notifier and its per-window cap) and a terminal-filed
/// responsibility change (per-target hourly cap). They still expire.
/// Operator-CLI kinds come from `operator_cli_gate::OPERATOR_CLI_KINDS`
/// (`KindSpec::reminders`).
/// SR2 round 4 (N4): a Personal employee's delegation card is never
/// reminded either — the reminder would push the owner-only card through
/// the generic channel chain that [`SELF_NOTIFYING_KINDS`] keeps it out of.
pub(crate) fn no_reminder(kind: &str) -> bool {
    kind == crate::responsibility::DECISION_KIND
        || kind == crate::isolation_background::PERSONAL_DELEGATION_KIND
        || operator_cli_gate::no_reminder(kind)
}

const SELF_NOTIFYING_KINDS: &[&str] = &[
    "goal_kickoff",
    // P2-A S-M7: pushed as a responsibility notice (policy, proactive gate,
    // durable per-window cap), never by the generic approval push.
    crate::responsibility::DECISION_KIND,
    // SR2: a Personal employee's delegation card shows its owner's task text
    // and is decided by that owner only (own account page); never pushed to
    // the deciders of the generic approval push.
    crate::isolation_background::PERSONAL_DELEGATION_KIND,
];

/// Hard cap on the generic push so a hung channel API can never stall the
/// caller that is filing the approval.
const NOTIFY_TIMEOUT: Duration = Duration::from_secs(15);

/// Approval payloads may later be executed against an exact authority hash.
/// Refuse credentials instead of mutating the authorized action at rest.
fn require_credential_free_payload(value: &Value) -> Result<(), String> {
    match value {
        Value::String(text) => {
            match duduclaw_security::credential_detect::contains_strict_credential(text) {
                Ok(false) => Ok(()),
                Ok(true) | Err(_) => Err("credentials are not accepted in approval payloads".into()),
            }
        }
        Value::Array(values) => values.iter().try_for_each(require_credential_free_payload),
        Value::Object(values) => values.values().try_for_each(require_credential_free_payload),
        _ => Ok(()),
    }
}

/// Keep execution proof separate from the non-executable presentation payload.
/// Query approvals resume the live caller, which retains its tokenized args.
fn approval_storage_payload(agent: &str, payload: &Value) -> Value {
    let mut stored = payload.clone();
    if let Some(tool) = payload.get("name").and_then(Value::as_str)
        && duduclaw_redaction::egress::USER_SUPPLIED_RESTORE_TOOLS.contains(&tool)
    {
        let grant = action_grant::ActionGrant::build(agent, tool, payload);
        stored[action_grant::ACTION_GRANT_KEY] = grant.to_json();
        stored["arguments"] = duduclaw_redaction::egress::argument_structure(
            payload.get("arguments").unwrap_or(&Value::Null));
    }
    duduclaw_redaction::token::mask_json_tokens_for_display(&mut stored);
    stored
}

fn serialize_approval_display<T: Serialize, S: serde::Serializer>(
    value: &T, serializer: S,
) -> Result<S::Ok, S::Error> {
    let value = serde_json::to_value(value).map_err(serde::ser::Error::custom)?;
    masked_approval_value(&value).serialize(serializer)
}

pub(crate) fn masked_approval_value(value: &Value) -> Value {
    let mut masked = value.clone();
    duduclaw_redaction::token::mask_json_tokens_for_display(&mut masked);
    duduclaw_security::credential_detect::mask_json(&mut masked);
    masked
}

// ── Types ───────────────────────────────────────────────────

pub mod action_grant;
pub(crate) mod chat_admin;
pub(crate) mod confirm_policy;
pub(crate) mod decision_service;
mod autopilot_consume;
pub(crate) mod mail_requester;
pub(crate) mod owner_confirm;
pub(crate) mod standing_send;
pub(crate) mod cli_egress;
pub(crate) mod outbound;
pub(crate) use outbound::{is_outbound_data_card, outbound_reviewer};
mod action_guard;
mod binding;
mod fixture_decision;
pub use fixture_decision::FIXTURE_DECISION_KIND;
pub mod policy_snapshot;
mod delivery;
pub(crate) use delivery::{CURRENT_TRUSTED_REPLY_TARGET, TrustedReplyTarget, scope_trusted_reply};
mod broker;
pub(crate) mod lifecycle;
mod admin_ai;
mod ag_ui;
pub(crate) use ag_ui::same_ag_ui_request;
mod turn_origin;
pub(crate) use turn_origin::{scope_turn, current_origin};
pub(crate) use binding::require_current_dashboard_role_in_home;
mod operations;
mod workflow_grants;
mod workflow_resume;
pub use workflow_grants::{
    AcceptedRevisionGrant, EffectTemplate, GrantRef, GrantRevocation, GrantSpec, OperationAuthority,
    RevisionGrantReadError,
};
pub use binding::{
    CURRENT_DECISION_CONTEXT, ConversationAudience, DecisionContext, ExecutionBinding, RequestKind, payload_hash,
    policy_revision, strict_policy_revision, WORKFLOW_ACTIVATION_KIND,
};
pub use operations::{OPERATION_LEASE_HELD, OperationClaim, OperationRecord, OperationState};
mod gates;
pub mod operator_cli_gate;
mod simulation;
mod store;
/// v1.82: the owner-only SQLite open `approvals.db` uses, shared with
/// `autopilot.db` (`autopilot_store::AutopilotStore::open`).
pub(crate) use store::{open_private_sqlite, secure_private_sidecars, PrivateConnection};
mod live_events;
pub use live_events::{decision_digest, decision_digest_at};
pub(crate) use live_events::{
    activation_facts, is_activation_record, decision_digest_with_activation,
    check_expected_digest, EXPECTED_DECISION_DIGEST, EXPECTED_DECISION_HOME,
};

/// SQLite-backed persistence for approvals. Mirrors the `events_store` /
/// `autopilot_store` idioms: `Mutex<Connection>`, WAL, self-healing
/// schema, parameterized SQL only.
pub struct ApprovalStore {
    conn: Mutex<PrivateConnection>,
    #[allow(dead_code)]
    db_path: Option<PathBuf>,
}

/// The single HITL approval primitive. Holds the [`ApprovalStore`] and
/// exposes the request → decide → poll/await lifecycle.
#[derive(Clone)]
pub struct ApprovalBroker {
    store: std::sync::Arc<ApprovalStore>,
}

/// RM-027: proof of a short exclusive decision lease on one pending
/// approval ([`ApprovalBroker::take_decision_lease`]). While it is live the
/// TTL sweep, `poll`, plain deciders and `withdraw` leave the row alone, so
/// a decided effect and its terminal state land together.
#[derive(Debug)]
pub struct DecisionLease {
    token: String,
}

/// RM-027 round 4: keeps a [`DecisionLease`] alive in the background for as
/// long as the decision is in flight ([`ApprovalBroker::keep_decision_lease`]).
///
/// A lease renewed once and then left alone lapses during any long internal
/// wait (an `agent.toml` advisory lock, say); the TTL sweep could then
/// expire the card while the side effect still commits. The keeper renews
/// it every quarter of its length: inside the TTL until
/// [`Self::mark_committed`], then without the TTL (the holder already passed
/// its final in-TTL check) until the terminal decision. Stops on drop.
///
/// RM-027 round 5: a committed lease has a **maximum lifetime**
/// (`committed_max`, counted from [`Self::mark_committed`]). Extensions
/// never reach past it, and once it is spent the keeper stops
/// ([`Self::expired`]) and the lease lapses: a holder stuck after its commit
/// can no longer keep the card pending forever — the journal of the
/// committed side effect takes over (its recovery takes a lease of its own).
#[derive(Debug)]
pub struct LeaseKeeper {
    committed: std::sync::Arc<std::sync::OnceLock<std::time::Instant>>,
    lost: std::sync::Arc<std::sync::atomic::AtomicBool>,
    expired: std::sync::Arc<std::sync::atomic::AtomicBool>,
    task: tokio::task::JoinHandle<()>,
}

#[cfg(test)]
mod tests;

/// WP20: whether a delivered destination differs from what the record already
/// records, i.e. whether it must be written back.
///
/// This matters because a reminder doubles as the retry for a first push that
/// found nothing: the record then still has `notify_channel = None`, while the
/// reminder's buttons are live in some chat. Without the write-back, the
/// inbound handler has nothing to match the presser against and those buttons
/// authorize no one.
pub(crate) fn notify_target_changed(rec: &ApprovalRecord, channel: &str, chat_id: &str) -> bool {
    rec.notify_channel.as_deref() != Some(channel) || rec.notify_chat_id.as_deref() != Some(chat_id)
}

pub use action_guard::{
    ALL_ACTION_GUARD_FINDINGS, ActionGuardFinding, analyze_action_guard_findings,
};

use action_guard::{
    SIMULATION_MAX_RISK_POINTS, SIMULATION_NARRATIVE_MAX_CHARS, SIMULATION_RISK_POINT_MAX_CHARS,
};
#[cfg(test)]
use broker::reminder_navigate_path;
pub use gates::{
    ActionGate, JudgeVerdict, approval_required_tools, irreversible_tools,
    maybe_irreversible_tools, resolve_action_gate, tool_is_irreversible,
    tool_is_maybe_irreversible, tool_requires_approval,
};
#[cfg(test)]
use simulation::{GROUNDING_MAX_SNIPPETS, GROUNDING_SNIPPET_MAX_CHARS, protected_wiki_namespaces};
pub use simulation::{
    SimulationNarrative, auto_approve_install, pending_summary_for_channel, render_grounding_block,
    require_approval_malformed, rule_requires_approval, simulation_grounding_snippets,
};

/// Opaque approval identifier (UUIDv4 string).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ApprovalId(String);

impl ApprovalId {
    pub fn new() -> Self {
        Self(uuid::Uuid::new_v4().to_string())
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for ApprovalId {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for ApprovalId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<String> for ApprovalId {
    fn from(s: String) -> Self {
        Self(s)
    }
}

/// Lifecycle status of an approval. Approved is the ONLY status a caller
/// may act on; every other terminal status is a denial (fail-closed).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApprovalStatus {
    Pending,
    Approved,
    Denied,
    Expired,
    Answered,
    Invalidated,
}

impl ApprovalStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            ApprovalStatus::Pending => "pending",
            ApprovalStatus::Approved => "approved",
            ApprovalStatus::Denied => "denied",
            ApprovalStatus::Expired => "expired",
            ApprovalStatus::Answered => "answered",
            ApprovalStatus::Invalidated => "invalidated",
        }
    }

    /// Parse from the DB text column. Unknown values fail closed to
    /// `Denied` (never `Approved`) so a corrupted row never authorizes.
    pub fn from_db(s: &str) -> Self {
        match s {
            "pending" => ApprovalStatus::Pending,
            "approved" => ApprovalStatus::Approved,
            "expired" => ApprovalStatus::Expired,
            "answered" => ApprovalStatus::Answered,
            "invalidated" => ApprovalStatus::Invalidated,
            _ => ApprovalStatus::Denied,
        }
    }

    /// True for any non-pending state (approved / denied / expired).
    pub fn is_terminal(self) -> bool {
        !matches!(self, ApprovalStatus::Pending)
    }

    /// True only when the caller is authorized to proceed.
    pub fn is_granted(self) -> bool {
        matches!(self, ApprovalStatus::Approved)
    }
}

/// Where an approval decision originated. `decided_by` is stored as free
/// text; this enum standardizes the common producers for the eventual
/// wire-up (channel reply / dashboard RPC / TTL sweep / programmatic).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionSource {
    Channel,
    Dashboard,
    Ttl,
    Api,
}

impl DecisionSource {
    pub fn as_str(self) -> &'static str {
        match self {
            DecisionSource::Channel => "channel",
            DecisionSource::Dashboard => "dashboard",
            DecisionSource::Ttl => DECIDED_BY_TTL,
            DecisionSource::Api => "api",
        }
    }
}

/// One row of the `approvals` table.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalRecord {
    pub id: ApprovalId,
    pub agent_id: String,
    /// "mcp_tool" | "autopilot_action" | "bus_task" | "browser_action" | ...
    pub action_kind: String,
    /// Human-readable summary of what is being approved.
    #[serde(serialize_with = "serialize_approval_display")]
    pub summary: String,
    /// Display-safe payload. Restore-query execution binds the original args
    /// through ActionGrant and resumes the live caller; this is not replay input.
    #[serde(serialize_with = "serialize_approval_display")]
    pub payload: Value,
    pub status: ApprovalStatus,
    pub created_at: String,
    pub decided_at: Option<String>,
    pub decided_by: Option<String>,
    pub ttl_seconds: i64,
    /// WP20: the channel the pending-approval push was actually delivered to
    /// (`telegram` / `slack` / …). `None` = never pushed (no destination, or a
    /// kind that owns its own notification). Persisted so the TTL reminder and
    /// the inbound button handler can both reason about "where did this go".
    #[serde(default)]
    pub notify_channel: Option<String>,
    /// WP20: the chat/user id the push was delivered to, paired with
    /// [`Self::notify_channel`].
    #[serde(default)]
    pub notify_chat_id: Option<String>,
    /// WP20: when the "about to expire" reminder was sent (RFC3339). `None` =
    /// not yet reminded; the column doubles as the race-safe once-only guard.
    #[serde(default)]
    pub reminded_at: Option<String>,
    /// D1 (WebDreamer arXiv:2411.06559): the ActionGuard judge's structured
    /// "what will the world look like after this call runs" simulation,
    /// stored as `{"world_state_change": "...", "risk_points": [...]}`
    /// ([`SimulationNarrative::to_json`]). `None` for every approval kind
    /// that never ran the maybe-irreversible judge (the overwhelming
    /// majority) — purely additive, never required. Downstream notifiers
    /// (D2, `approval_notify::approval_body` / `goal_notify`) render this as
    /// a forward-trajectory line above the approve/deny buttons.
    #[serde(default)]
    #[serde(serialize_with = "serialize_approval_display")]
    pub simulation: Option<Value>,
    #[serde(default)]
    pub request_kind: RequestKind,
    #[serde(default)]
    pub binding: Option<ExecutionBinding>,
    #[serde(default)]
    #[serde(serialize_with = "serialize_approval_display")]
    pub answer: Option<Value>,
    #[serde(default)]
    #[serde(serialize_with = "serialize_approval_display")]
    pub invalidated_reason: Option<String>,
    /// The person the run that raised this request works for
    /// (`crate::on_behalf_of`, wire form), stamped by the broker from the
    /// host, never from the request. Cards show it as 「由 ○○ 交辦」.
    #[serde(default)]
    pub on_behalf_of: Option<String>,
    /// Sanitized admin-AI execution outcome, written once after execution.
    #[serde(default)]
    #[serde(serialize_with = "serialize_approval_display")]
    pub execution_result: Option<Value>,
}

/// Who the run raising a request works for: the gateway's task-local
/// (a run inside the gateway process) or, in the `duduclaw mcp-server`
/// process, the `DUDUCLAW_ON_BEHALF_OF` the gateway set when it spawned the
/// employee. Never a value from the request itself.
pub(crate) fn raising_principal() -> Option<String> {
    crate::on_behalf_of::ON_BEHALF_OF.try_with(Clone::clone)
        .unwrap_or_else(|_| duduclaw_core::host_principal().map(|p| p.to_string()))
}

impl ApprovalRecord {
    /// The instant this approval expires (created_at + ttl). `None` if
    /// `created_at` is unparseable — treated as "already expired" by
    /// [`is_stale`] (fail-closed).
    pub(crate) fn expires_at(&self) -> Option<DateTime<Utc>> {
        let created = DateTime::parse_from_rfc3339(&self.created_at).ok()?;
        Some(created.with_timezone(&Utc) + chrono::Duration::seconds(self.ttl_seconds))
    }

    /// True if pending and past its TTL (or has an unparseable timestamp).
    pub(crate) fn is_stale(&self, now: DateTime<Utc>) -> bool {
        if self.status != ApprovalStatus::Pending {
            return false;
        }
        match self.expires_at() {
            Some(exp) => now >= exp,
            None => true, // unparseable created_at ⇒ fail closed
        }
    }

    /// The RFC3339 instant this approval expires, for rendering a human
    /// deadline in the channel message. `None` on an unparseable timestamp.
    pub fn deadline_rfc3339(&self) -> Option<String> {
        self.expires_at().map(|t| t.to_rfc3339())
    }

    /// The instant this approval expires, as a Unix epoch (seconds). Lets a
    /// dashboard client compute a live countdown with plain arithmetic instead
    /// of parsing RFC3339 client-side. `None` on an unparseable timestamp
    /// (mirrors [`Self::deadline_rfc3339`]).
    pub fn expires_at_epoch(&self) -> Option<i64> {
        self.expires_at().map(|t| t.timestamp())
    }

    /// WP20: true when the pending approval has burned through
    /// [`REMIND_AT_FRACTION`] of its TTL and has not been reminded yet — the
    /// "about to auto-deny" nudge is due.
    ///
    /// Deliberately NOT a new background loop: evaluated on the paths that
    /// already touch a pending row (`poll` — which `await_decision` drives every
    /// couple of seconds — and the `expire_stale` sweep).
    pub(crate) fn reminder_due(&self, now: DateTime<Utc>) -> bool {
        if self.status != ApprovalStatus::Pending || self.reminded_at.is_some() {
            return false;
        }
        // Too short a window for a nudge to be actionable — see
        // [`REMIND_MIN_TTL_SECONDS`].
        if self.ttl_seconds < REMIND_MIN_TTL_SECONDS {
            return false;
        }
        let Ok(created) = DateTime::parse_from_rfc3339(&self.created_at) else {
            return false; // unparseable ⇒ is_stale already denies it; no nudge
        };
        let created = created.with_timezone(&Utc);
        let elapsed = (now - created).num_milliseconds();
        let ttl_ms = self.ttl_seconds.saturating_mul(1000);
        if ttl_ms <= 0 {
            return false;
        }
        // Due once REMIND_AT_FRACTION of the window has elapsed, but not after
        // it has already expired (that path is a denial, not a reminder).
        elapsed >= (ttl_ms as f64 * REMIND_AT_FRACTION) as i64 && elapsed < ttl_ms
    }
}

// ── Store ───────────────────────────────────────────────────

pub(crate) use turn_origin::is_turn_cancelled;
