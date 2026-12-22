//! SQLite-backed message queue for inter-agent communication.
//!
//! Replaces `bus_queue.jsonl` with a durable store that tracks message
//! lifecycle (pending → acked → processing → done/failed), supports
//! timeout-based retry, and provides receipt verification.
//!
//! Multi-process safe: WAL mode + busy_timeout allows both the gateway
//! dispatcher and MCP subprocess to access concurrently (same pattern
//! as `CronStore`).

use std::path::{Path, PathBuf};

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tracing::{info, warn};

// ---------------------------------------------------------------------------
// Row types
// ---------------------------------------------------------------------------

/// Message status in the queue lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageStatus {
    Pending,
    Acked,
    Processing,
    Done,
    Failed,
}

impl MessageStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Acked => "acked",
            Self::Processing => "processing",
            Self::Done => "done",
            Self::Failed => "failed",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "acked" => Self::Acked,
            "processing" => Self::Processing,
            "done" => Self::Done,
            "failed" => Self::Failed,
            _ => Self::Pending,
        }
    }
}

/// One row in the `message_queue` table.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueueMessage {
    pub id: String,
    pub sender: String,
    pub target: String,
    pub payload: String,
    pub status: MessageStatus,
    pub retry_count: i32,
    pub delegation_depth: i32,
    pub origin_agent: Option<String>,
    pub sender_agent: Option<String>,
    pub error: Option<String>,
    pub response: Option<String>,
    pub created_at: String,
    pub acked_at: Option<String>,
    pub completed_at: Option<String>,
    /// Originating channel context for delegation callback forwarding.
    ///
    /// Format: `<channel_type>:<channel_id>[:<thread_id>]` (same grammar as
    /// the `DUDUCLAW_REPLY_CHANNEL` env var). When the MCP `send_to_agent`
    /// tool inserts a row, it captures the caller's reply-channel context
    /// here so the dispatcher can scope `REPLY_CHANNEL` around the target
    /// agent's Claude CLI subprocess — otherwise nested sub-agent
    /// delegations (the ones spawned by the dispatcher, not by
    /// `channel_reply`) inherit no channel context and their callback
    /// is never registered, causing sub-agent replies to be silently
    /// dropped (v1.8.14 — v1.8.15 issue).
    pub reply_channel: Option<String>,
    /// Wiki RL trust feedback turn id (v1.10). Originating per-turn ULID
    /// so sub-agent RAG citations attribute back to the right prediction
    /// error. `None` for messages enqueued by callers that don't have
    /// trust-tracking context (cron, webhook, programmatic).
    pub turn_id: Option<String>,
    /// Wiki RL trust feedback session id (v1.10). Channel session id used
    /// as the per-conversation cap budget key.
    pub session_id: Option<String>,
    /// P2-B: the sender had only half of its upstream turn identity and
    /// dropped both halves; the receiving run records the upstream as
    /// unknown instead of treating the message as having no upstream.
    pub upstream_unknown: bool,
    /// 2026-10-08: the lane the receiving run uses. `Some("explore")` makes
    /// the dispatcher run it read-only (`DUDUCLAW_LANE=explore`, explore
    /// built-in tools, third-party MCP servers through the gated proxy);
    /// any other value is read as explore too. `None` = normal.
    pub lane: Option<String>,
    /// The person the receiving run works for, wire form (see
    /// `crate::on_behalf_of`). Validated again by the dispatcher before use.
    #[serde(default)]
    pub on_behalf_of: Option<String>,
    /// Host-set department fence; presence always adds a fire-time check.
    #[serde(default)]
    pub autopilot_department: Option<String>,
    #[serde(default)]
    pub autopilot_rule_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnqueueOutcome {
    Inserted,
    AlreadyPresent,
}

impl QueueMessage {
    /// Compare immutable delivery identity, using the payload actually stored.
    /// Status, retries and timestamps can change after a successful enqueue.
    pub(crate) fn matches_enqueue(&self, expected: &QueueMessage) -> bool {
        self.id == expected.id
            && self.sender == expected.sender
            && self.target == expected.target
            && self.payload == duduclaw_security::credential_detect::mask(&expected.payload)
            && self.autopilot_department == expected.autopilot_department
            && self.autopilot_rule_id == expected.autopilot_rule_id
            && self.lane == expected.lane
            && self.origin_agent == expected.origin_agent
            && self.sender_agent == expected.sender_agent
            && self.delegation_depth == expected.delegation_depth
    }
}

// ---------------------------------------------------------------------------
// Store
// ---------------------------------------------------------------------------

/// P2-A M-5: open goal-loop / heartbeat messages (served by
/// `idx_mq_sender_status`, pinned by a query-plan test).
const OPEN_TASK_MESSAGES_SQL: &str = "SELECT id, sender, target, payload, status, retry_count, \
     delegation_depth, origin_agent, sender_agent, error, response, created_at, acked_at, \
     completed_at, reply_channel, turn_id, session_id, upstream_unknown, lane, on_behalf_of, autopilot_department, autopilot_rule_id \
     FROM message_queue \
     WHERE sender IN ('goal-loop-driver', 'heartbeat-scheduler') \
       AND status IN ('pending', 'acked', 'processing')";

/// Thread-safe SQLite message queue.
pub struct MessageQueue {
    conn: Mutex<Connection>,
    #[allow(dead_code)]
    db_path: PathBuf,
}

impl MessageQueue {
    /// Open (or create) the message queue at `<home>/message_queue.db`.
    pub fn open(home_dir: &Path) -> Result<Self, String> {
        let db_path = home_dir.join("message_queue.db");
        let conn = Connection::open(&db_path).map_err(|e| format!("open message queue: {e}"))?;
        Self::init_schema(&conn)?;
        info!(?db_path, "MessageQueue initialized");
        Ok(Self {
            conn: Mutex::new(conn),
            db_path,
        })
    }

    fn init_schema(conn: &Connection) -> Result<(), String> {
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA busy_timeout=5000;

             CREATE TABLE IF NOT EXISTS message_queue (
                 id              TEXT PRIMARY KEY,
                 sender          TEXT NOT NULL,
                 target          TEXT NOT NULL,
                 payload         TEXT NOT NULL,
                 status          TEXT NOT NULL DEFAULT 'pending',
                 retry_count     INTEGER NOT NULL DEFAULT 0,
                 delegation_depth INTEGER NOT NULL DEFAULT 0,
                 origin_agent    TEXT,
                 sender_agent    TEXT,
                 error           TEXT,
                 response        TEXT,
                 created_at      TEXT NOT NULL,
                 acked_at        TEXT,
                 completed_at    TEXT
             );

             CREATE INDEX IF NOT EXISTS idx_mq_status ON message_queue(status);
             CREATE INDEX IF NOT EXISTS idx_mq_target ON message_queue(target);
             CREATE INDEX IF NOT EXISTS idx_mq_created ON message_queue(created_at);
             CREATE INDEX IF NOT EXISTS idx_mq_sender_status ON message_queue(sender, status);

             -- Delegation callbacks: maps bus message_id → originating channel context
             -- so the dispatcher can forward sub-agent responses back to the user.
             CREATE TABLE IF NOT EXISTS delegation_callbacks (
                 message_id      TEXT PRIMARY KEY,
                 agent_id        TEXT NOT NULL,
                 channel_type    TEXT NOT NULL,
                 channel_id      TEXT NOT NULL,
                 thread_id       TEXT,
                 retry_count     INTEGER NOT NULL DEFAULT 0,
                 created_at      TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_dc_agent ON delegation_callbacks(agent_id);",
        )
        .map_err(|e| format!("init message_queue schema: {e}"))?;

        // v1.8.16 migration: propagate channel context through the delegation
        // chain so nested sub-agents spawned by the dispatcher inherit the
        // originating `DUDUCLAW_REPLY_CHANNEL`. Existing rows get NULL and
        // stay on the legacy (no-forward) path, which is what we want for
        // cleanup — new rows benefit from the fix.
        Self::ensure_column(conn, "message_queue", "reply_channel", "TEXT")?;

        // v1.10 migration: wiki RL trust feedback context. New rows
        // populated by `send_to_agent` MCP tool from `DUDUCLAW_TURN_ID` /
        // `DUDUCLAW_SESSION_ID` env vars; legacy rows stay NULL and skip
        // citation tracking (correct fallback — no signal to apply).
        Self::ensure_column(conn, "message_queue", "turn_id", "TEXT")?;
        Self::ensure_column(conn, "message_queue", "session_id", "TEXT")?;
        // P2-B: explicit "upstream identity dropped" marker.
        Self::ensure_column(
            conn,
            "message_queue",
            "upstream_unknown",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        // 2026-10-08: read-only explore lane for event-woken runs.
        Self::ensure_column(conn, "message_queue", "lane", "TEXT")?;
        // The person the receiving run works for (`on_behalf_of`, wire form
        // `user:<id>` / `unmapped:<channel>:<digest>`). Written by the MCP
        // server from its host env, or by the gateway from a task row.
        Self::ensure_column(conn, "message_queue", "on_behalf_of", "TEXT")?;
        Self::ensure_column(conn, "message_queue", "autopilot_department", "TEXT")?;
        Self::ensure_column(conn, "message_queue", "autopilot_rule_id", "TEXT")?;
        // B11: the employee whose own bot / app the originating conversation
        // came in through (NULL = shared bot / app or a legacy row).
        Self::ensure_column(conn, "delegation_callbacks", "sender_agent", "TEXT")?;
        Ok(())
    }

    /// Idempotent column addition for SQLite — checks PRAGMA table_info
    /// before running ALTER TABLE ADD COLUMN, so this is safe to call on
    /// every startup. SQLite doesn't support `ADD COLUMN IF NOT EXISTS`.
    fn ensure_column(
        conn: &Connection,
        table: &str,
        column: &str,
        coltype: &str,
    ) -> Result<(), String> {
        let pragma = format!("PRAGMA table_info({table})");
        let mut stmt = conn
            .prepare(&pragma)
            .map_err(|e| format!("prepare pragma for {table}: {e}"))?;
        let existing: Vec<String> = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(|e| format!("query pragma for {table}: {e}"))?
            .filter_map(|r| r.ok())
            .collect();
        if existing.iter().any(|c| c == column) {
            return Ok(());
        }
        conn.execute_batch(&format!(
            "ALTER TABLE {table} ADD COLUMN {column} {coltype}"
        ))
        .map_err(|e| format!("add {column} to {table}: {e}"))?;
        info!(table, column, "message_queue migration: added column");
        Ok(())
    }

    // ── Write operations ──────────────────────────────────────────

    /// Insert a new message into the queue.
    pub async fn enqueue(&self, msg: &QueueMessage) -> Result<(), String> {
        let conn = self.conn.lock().await;
        conn.execute(
            "INSERT INTO message_queue \
             (id, sender, target, payload, status, retry_count, delegation_depth, \
              origin_agent, sender_agent, created_at, reply_channel, turn_id, session_id, \
              upstream_unknown, lane, on_behalf_of, autopilot_department, autopilot_rule_id) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
            params![
                msg.id,
                msg.sender,
                msg.target,
                duduclaw_security::credential_detect::mask(&msg.payload),
                msg.status.as_str(),
                msg.retry_count,
                msg.delegation_depth,
                msg.origin_agent,
                msg.sender_agent,
                msg.created_at,
                msg.reply_channel,
                msg.turn_id,
                msg.session_id,
                msg.upstream_unknown,
                msg.lane,
                msg.on_behalf_of, msg.autopilot_department, msg.autopilot_rule_id,
            ],
        )
        .map_err(|e| format!("enqueue: {e}"))?;
        Ok(())
    }

    /// An id collision is success only for the exact same delivery. Keep the
    /// insert and comparison in one write transaction, including across processes.
    pub async fn enqueue_or_verify_exact(&self, msg: &QueueMessage) -> Result<EnqueueOutcome, String> {
        self.enqueue_or_verify_with(msg, |tx| tx.commit().map_err(|e| format!("commit exact enqueue: {e}"))).await
    }

    pub(crate) async fn enqueue_or_verify_with(
        &self, msg: &QueueMessage, publish: impl FnOnce(rusqlite::Transaction<'_>) -> Result<(), String>,
    ) -> Result<EnqueueOutcome, String> {
        let mut conn = self.conn.lock().await;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| format!("begin exact enqueue: {e}"))?;
        let inserted = tx.execute(
            "INSERT INTO message_queue
             (id, sender, target, payload, status, retry_count, delegation_depth,
              origin_agent, sender_agent, created_at, reply_channel, turn_id, session_id,
              upstream_unknown, lane, on_behalf_of, autopilot_department, autopilot_rule_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)
             ON CONFLICT(id) DO NOTHING",
            params![msg.id, msg.sender, msg.target,
                duduclaw_security::credential_detect::mask(&msg.payload),
                msg.status.as_str(), msg.retry_count, msg.delegation_depth,
                msg.origin_agent, msg.sender_agent, msg.created_at, msg.reply_channel,
                msg.turn_id, msg.session_id, msg.upstream_unknown, msg.lane, msg.on_behalf_of, msg.autopilot_department, msg.autopilot_rule_id],
        ).map_err(|e| format!("exact enqueue: {e}"))?;
        let outcome = if inserted == 1 {
            EnqueueOutcome::Inserted
        } else {
            let existing = tx.query_row(
                "SELECT id, sender, target, payload, status, retry_count, delegation_depth,
                 origin_agent, sender_agent, error, response, created_at, acked_at, completed_at,
                 reply_channel, turn_id, session_id, upstream_unknown, lane, on_behalf_of, autopilot_department, autopilot_rule_id
                 FROM message_queue WHERE id=?1",
                params![msg.id], Self::row_to_message,
            ).map_err(|e| format!("verify exact enqueue: {e}"))?;
            if !existing.matches_enqueue(msg) {
                return Err("queue id delivery mismatch".into());
            }
            EnqueueOutcome::AlreadyPresent
        };
        publish(tx)?;
        Ok(outcome)
    }

    /// Cancel only delegations not yet handed to the dispatcher. The existing
    /// failed terminal is never selected by pending/stale retry queries.
    pub(crate) async fn cancel_pending_turn(&self, session: &str, turn: &str) -> Result<usize, String> {
        let conn = self.conn.lock().await;
        conn.execute(
            "UPDATE message_queue SET status='failed', error='origin turn cancelled', completed_at=?3
             WHERE status='pending' AND session_id=?1 AND turn_id=?2",
            params![session, turn, Utc::now().to_rfc3339()],
        ).map_err(|e| format!("cancel pending turn delegations: {e}"))
    }

    /// Claim a pending snapshot without reviving a row cancelled since the read.
    pub(crate) async fn claim_pending(&self, id: &str) -> Result<bool, String> {
        let conn = self.conn.lock().await;
        conn.execute(
            "UPDATE message_queue SET status='acked', acked_at=?2 WHERE id=?1 AND status='pending'",
            params![id, Utc::now().to_rfc3339()],
        ).map(|n| n == 1).map_err(|e| format!("claim pending delegation: {e}"))
    }

    /// Mark a message as acknowledged (dispatcher has picked it up).
    pub async fn ack(&self, message_id: &str) -> Result<(), String> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().await;
        conn.execute(
            "UPDATE message_queue SET status = 'acked', acked_at = ?1 WHERE id = ?2",
            params![now, message_id],
        )
        .map_err(|e| format!("ack: {e}"))?;
        Ok(())
    }

    /// Mark a message as successfully completed with a response.
    pub async fn complete(&self, message_id: &str, response: &str) -> Result<(), String> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().await;
        conn.execute(
            "UPDATE message_queue SET status = 'done', response = ?1, completed_at = ?2 \
             WHERE id = ?3",
            params![duduclaw_security::credential_detect::mask(response), now, message_id],
        )
        .map_err(|e| format!("complete: {e}"))?;
        Ok(())
    }

    /// Mark a message as failed with an error message.
    pub async fn fail(&self, message_id: &str, error: &str) -> Result<(), String> {
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().await;
        conn.execute(
            "UPDATE message_queue SET status = 'failed', error = ?1, completed_at = ?2 \
             WHERE id = ?3",
            params![duduclaw_security::credential_detect::mask(error), now, message_id],
        )
        .map_err(|e| format!("fail: {e}"))?;
        Ok(())
    }

    /// Reset a stale message back to pending for retry.
    /// Put a message back to pending without counting a retry: the work was
    /// deferred (another execution holds the run), not attempted (R-L8).
    pub async fn defer_to_pending(&self, message_id: &str) -> Result<(), String> {
        let conn = self.conn.lock().await;
        conn.execute(
            "UPDATE message_queue SET status = 'pending', acked_at = NULL WHERE id = ?1 AND NOT (status='failed' AND COALESCE(error,'') IN ('stopped with origin turn','origin turn cancelled'))",
            params![message_id],
        )
        .map_err(|e| format!("defer_to_pending: {e}"))?;
        Ok(())
    }

    pub async fn reset_to_pending(&self, message_id: &str) -> Result<(), String> {
        let conn = self.conn.lock().await;
        conn.execute(
            "UPDATE message_queue SET status = 'pending', retry_count = retry_count + 1, \
             acked_at = NULL WHERE id = ?1 AND NOT (status='failed' AND COALESCE(error,'') IN ('stopped with origin turn','origin turn cancelled'))",
            params![message_id],
        )
        .map_err(|e| format!("reset_to_pending: {e}"))?;
        Ok(())
    }

    // ── Read operations ───────────────────────────────────────────

    /// Fetch up to `limit` pending messages, ordered by creation time.
    pub async fn pending_messages(&self, limit: usize) -> Result<Vec<QueueMessage>, String> {
        self.pending_messages_after(limit, None).await
    }

    /// Keyset pagination lets a dispatcher pass paused recipients without
    /// claiming them or starving other recipients behind a paused backlog.
    pub(crate) async fn pending_messages_after(
        &self,
        limit: usize,
        after: Option<(&str, &str)>,
    ) -> Result<Vec<QueueMessage>, String> {
        let conn = self.conn.lock().await;
        let mut stmt = conn
            .prepare(
                "SELECT id, sender, target, payload, status, retry_count, delegation_depth, \
                 origin_agent, sender_agent, error, response, created_at, acked_at, completed_at, \
                 reply_channel, turn_id, session_id, upstream_unknown, lane, on_behalf_of, autopilot_department, autopilot_rule_id \
                 FROM message_queue WHERE status = 'pending' \
                 AND (?2 IS NULL OR created_at > ?2 OR (created_at = ?2 AND id > ?3)) \
                 ORDER BY created_at ASC, id ASC LIMIT ?1",
            )
            .map_err(|e| format!("prepare pending: {e}"))?;

        let rows = stmt
            .query_map(params![limit as i64, after.map(|a| a.0), after.map(|a| a.1)], |row| Self::row_to_message(row))
            .map_err(|e| format!("query pending: {e}"))?;

        let mut result = Vec::new();
        for row in rows {
            match row {
                Ok(msg) => result.push(msg),
                Err(e) => warn!("skip malformed queue row: {e}"),
            }
        }
        Ok(result)
    }

    /// Find messages that were acked but not completed within `timeout_secs`.
    pub async fn stale_messages(&self, timeout_secs: i64) -> Result<Vec<QueueMessage>, String> {
        let cutoff = (Utc::now() - chrono::Duration::seconds(timeout_secs)).to_rfc3339();
        let conn = self.conn.lock().await;
        let mut stmt = conn
            .prepare(
                "SELECT id, sender, target, payload, status, retry_count, delegation_depth, \
                 origin_agent, sender_agent, error, response, created_at, acked_at, completed_at, \
                 reply_channel, turn_id, session_id, upstream_unknown, lane, on_behalf_of, autopilot_department, autopilot_rule_id \
                 FROM message_queue WHERE status = 'acked' AND acked_at < ?1",
            )
            .map_err(|e| format!("prepare stale: {e}"))?;

        let rows = stmt
            .query_map(params![cutoff], |row| Self::row_to_message(row))
            .map_err(|e| format!("query stale: {e}"))?;

        let mut result = Vec::new();
        for row in rows {
            match row {
                Ok(msg) => result.push(msg),
                Err(e) => warn!("skip malformed stale row: {e}"),
            }
        }
        Ok(result)
    }

    /// Look up a single message by ID.
    pub async fn get_by_id(&self, message_id: &str) -> Result<Option<QueueMessage>, String> {
        let conn = self.conn.lock().await;
        Self::message_by_id(&conn, message_id, None)
    }

    /// Recovery candidates come from the open queue, so completed history is
    /// not scanned on each Autopilot resume.
    pub(crate) async fn open_approval_handoff_ids(&self) -> Result<Vec<String>, String> {
        let conn = self.conn.lock().await;
        let mut stmt = conn.prepare(
            "SELECT id FROM message_queue WHERE status IN ('pending','acked')
             AND id >= ?1 AND id < ?1 || char(1114111)",
        ).map_err(|e| e.to_string())?;
        let rows = stmt.query_map([crate::autopilot_scope::APPROVAL_QUEUE_PREFIX], |row| row.get(0))
            .map_err(|e| e.to_string())?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(|e| e.to_string())
    }

    pub(crate) fn message_by_id(
        conn: &Connection, message_id: &str, status: Option<MessageStatus>,
    ) -> Result<Option<QueueMessage>, String> {
        conn.query_row(
            "SELECT id, sender, target, payload, status, retry_count, delegation_depth, \
             origin_agent, sender_agent, error, response, created_at, acked_at, completed_at, \
             reply_channel, turn_id, session_id, upstream_unknown, lane, on_behalf_of, autopilot_department, autopilot_rule_id \
             FROM message_queue WHERE id = ?1 AND (?2 IS NULL OR status = ?2)",
            params![message_id, status.map(|state| state.as_str())],
            |row| Self::row_to_message(row),
        )
        .optional()
        .map_err(|e| format!("get_by_id: {e}"))
    }

    /// Keep the actual row stable across an approval handoff decision.
    /// When both ledgers are needed, lock the Autopilot writer first.
    pub(crate) async fn with_approval_row<T>(
        &self, snapshot: &QueueMessage,
        apply: impl FnOnce(&rusqlite::Transaction<'_>, QueueMessage) -> Result<T, String> + Send,
    ) -> Result<Option<T>, String> {
        let mut conn = self.conn.lock().await;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| format!("lock approval queue row: {e}"))?;
        let Some(current) = Self::message_by_id(&tx, &snapshot.id, Some(snapshot.status))? else {
            return Ok(None);
        };
        if current.retry_count != snapshot.retry_count || current.acked_at != snapshot.acked_at
            || crate::execution_source::queue_material(&current) != crate::execution_source::queue_material(snapshot)
        {
            return Ok(None);
        }
        let result = apply(&tx, current)?;
        tx.commit().map_err(|e| format!("commit approval queue row: {e}"))?;
        Ok(Some(result))
    }

    pub(crate) async fn claim_approval_pending(&self, snapshot: &QueueMessage) -> Result<Option<QueueMessage>, String> {
        if snapshot.status != MessageStatus::Pending { return Ok(None); }
        self.with_approval_row(snapshot, |tx, mut current| {
            let now = Utc::now().to_rfc3339();
            tx.execute("UPDATE message_queue SET status='acked', acked_at=?2 WHERE id=?1 AND status='pending'",
                params![current.id, now]).map_err(|e| format!("claim approval queue row: {e}"))?;
            current.status = MessageStatus::Acked;
            current.acked_at = Some(now);
            Ok(current)
        }).await
    }

    /// Boot-only: messages with this id prefix that a previous process
    /// picked up but never settled go back to `pending`. Returns how many.
    pub async fn requeue_unsettled_with_prefix(&self, prefix: &str) -> Result<usize, String> {
        let conn = self.conn.lock().await;
        conn.execute(
            "UPDATE message_queue SET status = 'pending', acked_at = NULL
             WHERE status IN ('acked', 'processing') AND id >= ?1 AND id < ?1 || char(1114111)",
            params![prefix],
        )
        .map_err(|e| format!("requeue unsettled: {e}"))
    }

    /// Id and status of every message whose id starts with `prefix`
    /// (exact leading-bytes compare, no pattern characters).
    pub async fn statuses_with_prefix(
        &self,
        prefix: &str,
    ) -> Result<Vec<(String, MessageStatus)>, String> {
        let conn = self.conn.lock().await;
        let mut stmt = conn
            .prepare(
                "SELECT id, status FROM message_queue WHERE id >= ?1 AND id < ?1 || char(1114111)",
            )
            .map_err(|e| format!("prepare prefix: {e}"))?;
        let rows = stmt
            .query_map(params![prefix], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    MessageStatus::from_str(&row.get::<_, String>(1)?),
                ))
            })
            .map_err(|e| format!("query prefix: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("collect prefix: {e}"))?;
        Ok(rows)
    }

    /// Single place to decode a `message_queue` row into a `QueueMessage`.
    /// Column order must match the SELECT statements above.
    fn row_to_message(row: &rusqlite::Row<'_>) -> rusqlite::Result<QueueMessage> {
        Ok(QueueMessage {
            autopilot_department: row.get(20)?, autopilot_rule_id: row.get(21)?,
            id: row.get(0)?,
            sender: row.get(1)?,
            target: row.get(2)?,
            payload: row.get(3)?,
            status: MessageStatus::from_str(&row.get::<_, String>(4).unwrap_or_default()),
            retry_count: row.get(5)?,
            delegation_depth: row.get(6)?,
            origin_agent: row.get(7)?,
            sender_agent: row.get(8)?,
            error: row.get(9)?,
            response: row.get(10)?,
            created_at: row.get(11)?,
            acked_at: row.get(12)?,
            completed_at: row.get(13)?,
            reply_channel: row.get(14)?,
            turn_id: row.get(15)?,
            session_id: row.get(16)?,
            upstream_unknown: row.get::<_, Option<bool>>(17)?.unwrap_or(false),
            lane: row.get(18)?,
            on_behalf_of: row.get(19)?,
        })
    }

    /// P2-A M-5: every still-open (pending / acked / processing) message of
    /// the goal-loop driver and the heartbeat scheduler — one indexed query
    /// for a stop reconciliation, instead of one scan per tree member.
    pub async fn open_task_messages(&self) -> Result<Vec<QueueMessage>, String> {
        let conn = self.conn.lock().await;
        let mut stmt = conn
            .prepare(OPEN_TASK_MESSAGES_SQL)
            .map_err(|e| format!("prepare open task messages: {e}"))?;
        let rows = stmt
            .query_map([], |row| Self::row_to_message(row))
            .map_err(|e| format!("query open task messages: {e}"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("collect open task messages: {e}"))
    }

    /// P2-A: every goal-loop work message for one task — the fixed-id
    /// durable form (`goal:<task>:<iter>`) and the marker form
    /// (`[goal-loop task_id=<task> iter=…]` at the start of the payload).
    /// Read-only; used by stop reconciliation.
    /// Only rows the goal-loop driver enqueued count: a payload carrying a
    /// forged `[goal-loop task_id=…` marker from any other sender is not a
    /// round of that task (P2-A S-L13).
    pub async fn goal_messages_for_task(&self, task_id: &str) -> Result<Vec<QueueMessage>, String> {
        let escape = |s: &str| {
            s.replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_")
        };
        let id_pattern = format!("goal:{}:%", escape(task_id));
        let marker_pattern = format!("[goal-loop task_id={} iter=%", escape(task_id));
        let conn = self.conn.lock().await;
        let mut stmt = conn
            .prepare(
                "SELECT id, sender, target, payload, status, retry_count, delegation_depth, \
                 origin_agent, sender_agent, error, response, created_at, acked_at, completed_at, \
                 reply_channel, turn_id, session_id, upstream_unknown, lane, on_behalf_of, autopilot_department, autopilot_rule_id \
                 FROM message_queue \
                 WHERE sender = 'goal-loop-driver' \
                   AND (id LIKE ?1 ESCAPE '\\' OR payload LIKE ?2 ESCAPE '\\') \
                 ORDER BY created_at ASC",
            )
            .map_err(|e| format!("prepare goal messages: {e}"))?;
        let rows = stmt
            .query_map(params![id_pattern, marker_pattern], |row| Self::row_to_message(row))
            .map_err(|e| format!("query goal messages: {e}"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("collect goal messages: {e}"))
    }

    /// Count messages by status.
    pub async fn count_by_status(&self) -> Result<Vec<(String, i64)>, String> {
        let conn = self.conn.lock().await;
        let mut stmt = conn
            .prepare("SELECT status, COUNT(*) FROM message_queue GROUP BY status")
            .map_err(|e| format!("prepare count: {e}"))?;

        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(|e| format!("query count: {e}"))?;

        let mut result = Vec::new();
        for row in rows.flatten() {
            result.push(row);
        }
        Ok(result)
    }

    // ── Delegation callbacks ─────────────────────────────────────

    /// Record a delegation callback so the dispatcher can forward
    /// the sub-agent's response back to the originating channel.
    pub async fn register_callback(&self, cb: &DelegationCallback) -> Result<(), String> {
        let conn = self.conn.lock().await;
        conn.execute(
            "INSERT OR IGNORE INTO delegation_callbacks \
             (message_id, agent_id, channel_type, channel_id, thread_id, retry_count, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                cb.message_id,
                cb.agent_id,
                cb.channel_type,
                cb.channel_id,
                cb.thread_id,
                cb.retry_count,
                cb.created_at,
            ],
        )
        .map_err(|e| format!("register_callback: {e}"))?;
        Ok(())
    }

    /// Atomically consume a delegation callback by message_id (DELETE RETURNING).
    /// Returns `None` if no callback was registered for this message.
    pub async fn take_callback(
        &self,
        message_id: &str,
    ) -> Result<Option<DelegationCallback>, String> {
        let conn = self.conn.lock().await;
        conn.query_row(
            "DELETE FROM delegation_callbacks WHERE message_id = ?1 \
             RETURNING message_id, agent_id, channel_type, channel_id, thread_id, retry_count, created_at",
            params![message_id],
            |row| {
                Ok(DelegationCallback {
                    message_id: row.get(0)?,
                    agent_id: row.get(1)?,
                    channel_type: row.get(2)?,
                    channel_id: row.get(3)?,
                    thread_id: row.get(4)?,
                    retry_count: row.get(5)?,
                    created_at: row.get(6)?,
                })
            },
        )
        .optional()
        .map_err(|e| format!("take_callback: {e}"))
    }

    /// Clean up callbacks older than 24 hours (orphans from crashed sessions).
    pub async fn cleanup_stale_callbacks(&self) -> Result<usize, String> {
        let cutoff = (Utc::now() - chrono::Duration::hours(24)).to_rfc3339();
        let conn = self.conn.lock().await;
        conn.execute(
            "DELETE FROM delegation_callbacks WHERE created_at < ?1",
            params![cutoff],
        )
        .map(|n| n)
        .map_err(|e| format!("cleanup_stale_callbacks: {e}"))
    }
}

// ---------------------------------------------------------------------------
// Delegation callback row type
// ---------------------------------------------------------------------------

/// A callback record linking a bus message_id to the channel context
/// that should receive the sub-agent's response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DelegationCallback {
    pub message_id: String,
    pub agent_id: String,
    pub channel_type: String,
    pub channel_id: String,
    pub thread_id: Option<String>,
    pub retry_count: i32,
    pub created_at: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    // Security regression; not run (owner forbids builds).
    #[tokio::test]
    async fn queue_sink_masks_payload_response_and_error() {
        let tmp = TempDir::new().unwrap();
        let q = MessageQueue::open(tmp.path()).unwrap();
        let mut msg = sample_msg("credential-message", None);
        msg.payload = "password: fixture-payload".into();
        q.enqueue(&msg).await.unwrap();
        q.complete(&msg.id, "token: fixture-response").await.unwrap();
        q.fail(&msg.id, "密碼：fixture-error").await.unwrap();
        let conn = q.conn.lock().await;
        let stored: String = conn.query_row("SELECT payload || response || error FROM message_queue WHERE id=?1", [&msg.id], |r| r.get(0)).unwrap();
        assert!(!stored.contains("fixture-"));
    }

    use tempfile::TempDir;

    /// Third review L3-9: the stop reconciliation's queue read uses the
    /// `(sender, status)` index, not a table scan.
    #[tokio::test]
    async fn open_task_messages_uses_the_sender_status_index() {
        let tmp = TempDir::new().unwrap();
        let q = MessageQueue::open(tmp.path()).unwrap();
        let conn = q.conn.lock().await;
        let plan: Vec<String> = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {OPEN_TASK_MESSAGES_SQL}"))
            .unwrap()
            .query_map([], |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let text = plan.join(" | ");
        assert!(text.contains("idx_mq_sender_status"), "{text}");
        assert!(!text.contains("SCAN message_queue"), "{text}");
    }

    #[tokio::test]
    async fn department_queue_tags_roundtrip_and_bind_exact_delivery() {
        let dir = tempfile::tempdir().unwrap();
        let queue = MessageQueue::open(dir.path()).unwrap();
        let mut legacy = serde_json::to_value(sample_msg("legacy", None)).unwrap();
        legacy.as_object_mut().unwrap().remove("autopilot_department");
        legacy.as_object_mut().unwrap().remove("autopilot_rule_id");
        let legacy: QueueMessage = serde_json::from_value(legacy).unwrap();
        assert!(legacy.autopilot_department.is_none());
        assert!(legacy.autopilot_rule_id.is_none());
        queue.enqueue(&legacy).await.unwrap();
        assert!(queue.get_by_id("legacy").await.unwrap().unwrap().autopilot_department.is_none());
        let mut tagged = sample_msg("tagged", None);
        tagged.autopilot_department = Some("sales".into());
        tagged.autopilot_rule_id = Some("rule".into());
        queue.enqueue_or_verify_exact(&tagged).await.unwrap();
        let read = queue.get_by_id("tagged").await.unwrap().unwrap();
        assert_eq!(read.autopilot_department, tagged.autopilot_department);
        assert_eq!(read.autopilot_rule_id, tagged.autopilot_rule_id);
        assert_eq!(queue.enqueue_or_verify_exact(&tagged).await.unwrap(), EnqueueOutcome::AlreadyPresent);
        tagged.autopilot_department = None;
        assert!(queue.enqueue_or_verify_exact(&tagged).await.is_err());
        tagged.autopilot_department = Some("sales".into());
        tagged.autopilot_rule_id = Some("different".into());
        assert!(queue.enqueue_or_verify_exact(&tagged).await.is_err());
    }

    fn sample_msg(id: &str, reply_channel: Option<&str>) -> QueueMessage {
        QueueMessage {
            autopilot_department: None,
            autopilot_rule_id: None,
            id: id.into(),
            sender: "agnes".into(),
            target: "duduclaw-tl".into(),
            payload: "hello".into(),
            status: MessageStatus::Pending,
            retry_count: 0,
            delegation_depth: 1,
            origin_agent: Some("agnes".into()),
            sender_agent: Some("agnes".into()),
            error: None,
            response: None,
            created_at: "2026-04-21T00:00:00Z".into(),
            acked_at: None,
            completed_at: None,
            reply_channel: reply_channel.map(str::to_string),
            turn_id: None,
            session_id: None,
            upstream_unknown: false,
            lane: None,
            on_behalf_of: None,
        }
    }

    #[tokio::test]
    async fn cancel_pending_turn_is_exact_and_cannot_be_revived_by_snapshot() {
        let tmp = TempDir::new().unwrap();
        let queue = MessageQueue::open(tmp.path()).unwrap();
        for (id, session, turn) in [("cancel", "s", "t"), ("other-turn", "s", "other"),
            ("other-session", "other", "t"), ("dispatched", "s", "t")] {
            let mut msg = sample_msg(id, None);
            msg.session_id = Some(session.into());
            msg.turn_id = Some(turn.into());
            queue.enqueue(&msg).await.unwrap();
        }
        assert!(queue.claim_pending("dispatched").await.unwrap());
        let snapshot = queue.pending_messages(10).await.unwrap();
        assert_eq!(snapshot.len(), 3);
        assert_eq!(queue.cancel_pending_turn("s", "t").await.unwrap(), 1);
        assert!(!queue.claim_pending("cancel").await.unwrap());
        assert_eq!(queue.get_by_id("cancel").await.unwrap().unwrap().status, MessageStatus::Failed);
        assert_eq!(queue.get_by_id("dispatched").await.unwrap().unwrap().status, MessageStatus::Acked);
        assert_eq!(queue.stale_messages(-1).await.unwrap().len(), 1);
        assert!(queue.claim_pending("other-turn").await.unwrap());
        assert!(queue.claim_pending("other-session").await.unwrap());
    }

    #[tokio::test]
    async fn reply_channel_round_trips_through_pending() {
        let tmp = TempDir::new().unwrap();
        let queue = MessageQueue::open(tmp.path()).unwrap();
        queue
            .enqueue(&sample_msg("m1", Some("discord:1495790276264853625")))
            .await
            .unwrap();
        let pending = queue.pending_messages(10).await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(
            pending[0].reply_channel.as_deref(),
            Some("discord:1495790276264853625"),
        );
    }

    #[tokio::test]
    async fn reply_channel_null_is_preserved() {
        let tmp = TempDir::new().unwrap();
        let queue = MessageQueue::open(tmp.path()).unwrap();
        queue.enqueue(&sample_msg("m2", None)).await.unwrap();
        let fetched = queue.get_by_id("m2").await.unwrap().unwrap();
        assert_eq!(fetched.reply_channel, None);
    }

    #[tokio::test]
    async fn ensure_column_is_idempotent_on_legacy_db() {
        // Simulate a pre-v1.8.16 database where the table exists without
        // the `reply_channel` column. `init_schema` on startup must add
        // the column without data loss, and subsequent startups must
        // be no-ops.
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("message_queue.db");

        {
            // Manually create the legacy schema (no reply_channel column).
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE message_queue (
                     id TEXT PRIMARY KEY, sender TEXT NOT NULL, target TEXT NOT NULL,
                     payload TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'pending',
                     retry_count INTEGER NOT NULL DEFAULT 0,
                     delegation_depth INTEGER NOT NULL DEFAULT 0,
                     origin_agent TEXT, sender_agent TEXT,
                     error TEXT, response TEXT,
                     created_at TEXT NOT NULL, acked_at TEXT, completed_at TEXT);
                 INSERT INTO message_queue (id, sender, target, payload, created_at)
                     VALUES ('legacy-1','agnes','tl','hi','2026-01-01T00:00:00Z');",
            )
            .unwrap();
        }

        // First open: column is added.
        let _ = MessageQueue::open(tmp.path()).unwrap();
        // Second open: ensure_column is a no-op, no error.
        let queue = MessageQueue::open(tmp.path()).unwrap();

        // Legacy row is intact and reads back with NULL reply_channel.
        let legacy = queue.get_by_id("legacy-1").await.unwrap().unwrap();
        assert_eq!(legacy.reply_channel, None);
        assert_eq!(legacy.autopilot_department, None);
        assert_eq!(legacy.autopilot_rule_id, None);
        assert_eq!(legacy.sender, "agnes");
    }
}
