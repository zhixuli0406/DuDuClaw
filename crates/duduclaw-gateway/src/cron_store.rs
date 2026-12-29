//! SQLite-backed persistent store for cron tasks.
//!
//! Replaces the legacy `cron_tasks.jsonl` file with a proper relational store
//! that supports CRUD, run history, and concurrent access from both the gateway
//! process (`CronScheduler`, dashboard handlers) and the MCP subprocess
//! (`handle_schedule_task`). WAL mode + 5s busy_timeout enables multi-process
//! safety without explicit coordination.

use std::path::{Path, PathBuf};

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tracing::{info, warn};

pub mod queue;
pub use queue::{
    DELIVERY_UNCERTAIN_ON_RESTART, ERROR_CRON_QUEUE_FULL, ERROR_INTERRUPTED_BY_RESTART,
    ERROR_QUEUE_TIMED_OUT, EnqueueOutcome, EnqueueRequest, PendingSettlements, QueueRunStatus,
    QueueRunSubstatus, QueueSettlement, QueueStoreError, QueueSummary, QueueTriggerSource,
    QueuedRunRow, SettlementFlushReport, SettlementOutcome, StartupRecoveryReport,
    TaskQueueSnapshot,
};
#[cfg(test)]
mod queue_tests;
mod scoped;
pub use scoped::MAX_CRON_BYTES;
pub(crate) use scoped::{requires_admission, scoped_cron_timezone_allowed, validate_scoped_schedule};

/// One row in the `cron_tasks` table.
///
/// `notify_channel` / `notify_chat_id` / `notify_thread_id` are optional
/// routing hints: when present, the scheduler delivers the agent's response
/// to that channel after a successful run. When absent, the run is recorded
/// silently (same as pre-v1.8.22 behaviour).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CronTaskRow {
    pub id: String,
    pub name: String,
    pub agent_id: String,
    pub cron: String,
    pub task: String,
    pub enabled: bool,
    pub created_at: String,
    pub updated_at: String,
    pub last_run_at: Option<String>,
    pub last_status: Option<String>,
    pub last_error: Option<String>,
    pub run_count: i64,
    pub failure_count: i64,
    /// Target channel type: "discord" | "telegram" | "line" | "slack" |
    /// "whatsapp" | "feishu" | "webchat". `None` → no auto-delivery.
    #[serde(default)]
    pub notify_channel: Option<String>,
    /// Target chat / channel / room ID on the notify platform.
    #[serde(default)]
    pub notify_chat_id: Option<String>,
    /// Optional Discord thread ID (only meaningful when notify_channel="discord").
    #[serde(default)]
    pub notify_thread_id: Option<String>,
    /// IANA timezone name (e.g. "Asia/Taipei") for interpreting `cron`.
    /// `None` → UTC (legacy behaviour pre-v1.8.23). Invalid names fall
    /// back to UTC at evaluation time.
    #[serde(default)]
    pub cron_timezone: Option<String>,
    /// Trigger kind (G3, event-triggered cron): `"time"` (default, legacy —
    /// fire purely on the cron schedule), `"condition"` (at each due cron
    /// slot, run `condition_script` in a sandbox and fire only when it
    /// reports `{fire:true}`), or `"on_exit"` (at each due slot, run
    /// `watch_command` and fire only when it exits with status 0). Unknown /
    /// empty values fall back to `"time"` at load time. See
    /// [`crate::condition_eval::TriggerKind`].
    #[serde(default = "default_trigger_kind")]
    pub trigger_kind: String,
    /// Condition script for `trigger_kind = "condition"`: either an inline
    /// shell/interpreter body or a path to an existing executable file.
    /// It receives the prior [`Self::condition_state`] via the
    /// `DUDUCLAW_CRON_STATE` env var and must print `{fire, message?, state?}`
    /// JSON to stdout. `None` for non-condition tasks.
    #[serde(default)]
    pub condition_script: Option<String>,
    /// Persisted condition state (JSON string, ≤16 KiB) carried across
    /// evaluations. Written back from the script's `state` field after each
    /// successful evaluation. `None` before the first evaluation. Oversized
    /// state is rejected fail-closed and never stored.
    #[serde(default)]
    pub condition_state: Option<String>,
    /// Watched command for `trigger_kind = "on_exit"`: a shell command run
    /// (sandboxed) at each due slot; the task fires only when it exits 0.
    /// `None` for non-`on_exit` tasks.
    #[serde(default)]
    pub watch_command: Option<String>,
    /// Host-carried human origin. Legacy NULL rows remain background work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_behalf_of: Option<String>,
    /// Immutable dashboard creator; legacy and MCP rows have no proven creator.
    #[serde(default)]
    pub created_by_user_id: Option<String>,
    /// Last dashboard employee who activated or edited this job.
    #[serde(default)]
    pub scoped_by_user_id: Option<String>,
    #[serde(default)]
    pub notify_sender: Option<String>,
    #[serde(default)]
    pub notify_origin: Option<String>,
    #[serde(default)]
    pub last_delivery_status: Option<String>,
    #[serde(default)]
    pub last_delivery_reason: Option<String>,
    /// Opaque id of the gateway-held proof of the human behind
    /// `notify_origin` ([`crate::recipient_guard::origin`]); the tuple lives
    /// only in the gateway's `sessions.db` and is re-verified by id before
    /// every delivery. `None` ⇒ a delivery to `notify_origin` is refused
    /// (`origin_unproven`). v1.81 WebChat rows get one from the gateway's
    /// startup backfill when their creator still passes the live checks.
    /// Never serialized out.
    #[serde(default, skip_serializing)]
    pub notify_origin_proof: Option<String>,
}

/// serde default for [`CronTaskRow::trigger_kind`].
fn default_trigger_kind() -> String {
    "time".to_string()
}

impl CronTaskRow {
    /// Safe, stable reason for display outside the Admin-only error details.
    pub fn skip_reason(&self) -> Option<&'static str> {
        (self.last_error.as_deref() == Some(crate::cron_scheduler::SCOPED_SCHEDULE_SKIPPED))
            .then_some("timezone_or_interval")
    }

    /// Build a fresh row with sensible defaults and `created_at`/`updated_at` set to now.
    pub fn new(id: String, name: String, agent_id: String, cron: String, task: String) -> Self {
        let now = Utc::now().to_rfc3339();
        Self {
            id,
            name,
            agent_id,
            cron,
            task,
            enabled: true,
            created_at: now.clone(),
            updated_at: now,
            last_run_at: None,
            last_status: None,
            last_error: None,
            run_count: 0,
            failure_count: 0,
            notify_channel: None,
            notify_chat_id: None,
            notify_thread_id: None,
            cron_timezone: None,
            trigger_kind: default_trigger_kind(),
            condition_script: None,
            condition_state: None,
            watch_command: None,
            on_behalf_of: None,
            created_by_user_id: None,
            scoped_by_user_id: None,
            notify_sender: None,
            notify_origin: None,
            last_delivery_status: None,
            last_delivery_reason: None,
            notify_origin_proof: None,
        }
    }

    /// True iff this row is configured to deliver its response to a channel.
    pub fn has_notify_target(&self) -> bool {
        matches!(&self.notify_channel, Some(ch) if !ch.is_empty())
            && matches!(&self.notify_chat_id, Some(id) if !id.is_empty())
    }
}

/// Notification outcome is independent of the employee execution outcome.
/// `Refused` carries the closed reason code of a fire-time refusal (e.g.
/// [`crate::recipient_guard::origin::OriginDenial::code`]).
#[derive(Debug, Clone, Copy)]
pub enum DeliveryOutcome { Delivered, Failed, Refused(&'static str) }

/// Persistent, thread-safe cron task store.
pub struct CronStore {
    conn: Mutex<Connection>,
    #[allow(dead_code)]
    db_path: PathBuf,
}

impl CronStore {
    /// A bound cron never falls back to its legacy prompt after disarm/rollback.
    pub async fn bind_workflow(
        &self,
        id: &str,
        activation_id: &str,
        material_hash: &str
    ) -> Result<(), String> {
        let mut conn = self.conn.lock().await;
        verify_io()?;
        let existing: Option<(String, String)> = conn
            .query_row(
                "SELECT activation_id,material_hash FROM cron_workflow_bindings WHERE cron_id=?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?))
            )
            .optional()
            .map_err(|e| e.to_string())?;
        if let Some(existing) = existing {
            if existing != (activation_id.into(), material_hash.into()) {
                return Err("cron already bound to different workflow".into());
            }
            return Ok(());
        }
        let disabled: bool = conn
            .query_row(
                "SELECT enabled=0 FROM cron_tasks WHERE id=?1",
                params![id],
                |r| r.get(0)
            )
            .map_err(|_| "workflow cron missing")?;
        if !disabled {
            return Err("workflow cron must start disabled".into());
        }
        let tx = begin_write(&mut conn)?;
        tx.execute(
            "INSERT INTO cron_workflow_bindings VALUES(?1,?2,?3)",
            params![id, activation_id, material_hash]
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "INSERT INTO cron_routine_cursors VALUES(?1,?2,?3) ON CONFLICT(cron_id,material_hash) DO NOTHING",
            params![id, material_hash, Utc::now().timestamp()]
        )
        .map_err(|e| e.to_string())?;
        commit_write(tx)
    }
    pub async fn workflow_binding(&self, id: &str) -> Result<Option<(String, String)>, String> {
        let conn = self.conn.lock().await;
        verify_io()?;
        conn.query_row(
                "SELECT activation_id,material_hash FROM cron_workflow_bindings WHERE cron_id=?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?))
            )
            .optional()
            .map_err(|e| e.to_string())
    }
    /// Cursor belongs to the immutable accepted routine, never to manual runs.
    /// Initial observation starts at binding time; old pre-acceptance slots are not replayed.
    pub async fn routine_cursor(&self, id: &str, material_hash: &str) -> Result<i64, String> {
        let mut guard = self.conn.lock().await;
        let conn = begin_write(&mut guard)?;
        conn.execute(
            "INSERT INTO cron_routine_cursors(cron_id,material_hash,cursor_unix) VALUES(?1,?2,?3) ON CONFLICT(cron_id,
                material_hash) DO NOTHING",
            params![id, material_hash, Utc::now().timestamp()]
        )
        .map_err(|e| e.to_string())?;
        let value = conn.query_row(
            "SELECT cursor_unix FROM cron_routine_cursors WHERE cron_id=?1 AND material_hash=?2",
            params![id, material_hash],
            |r| r.get(0)
        )
        .map_err(|e| e.to_string())?;
        commit_write(conn)?;
        Ok(value)
    }
    /// Advance only after the workflow run and its queue outbox are durable.
    /// MAX makes competing schedulers and late acknowledgements monotonic.
    pub async fn advance_routine_cursor(
        &self,
        id: &str,
        material_hash: &str,
        slot: i64
    ) -> Result<(), String> {
        let mut guard = self.conn.lock().await;
        let conn = begin_write(&mut guard)?;
        conn.execute(
                "UPDATE cron_routine_cursors SET cursor_unix=MAX(cursor_unix,?3) WHERE cron_id=?1 AND material_hash=?2",
                params![id, material_hash, slot]
            )
            .map_err(|e| e.to_string())?;
        commit_write(conn)?;
        Ok(())
    }
    /// Record occurrences in `(from, to]` as given up on and move the cursor
    /// to `to`, in one transaction. The row's status shows `skipped` with the
    /// count; the failure counter is not touched.
    pub async fn record_routine_skip(
        &self,
        id: &str,
        material_hash: &str,
        from: i64,
        to: i64,
        slots: u64,
    ) -> Result<(), String> {
        let mut conn = self.conn.lock().await;
        verify_io()?;
        let tx = begin_write(&mut conn)?;
        tx.execute(
            "INSERT INTO cron_routine_skips VALUES(?1,?2,?3,?4,?5,?6)
                ON CONFLICT(cron_id,material_hash,from_unix) DO NOTHING",
            params![id, material_hash, from, to, slots as i64, Utc::now().to_rfc3339()],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "UPDATE cron_routine_cursors SET cursor_unix=MAX(cursor_unix,?3) WHERE cron_id=?1 AND material_hash=?2",
            params![id, material_hash, to],
        )
        .map_err(|e| e.to_string())?;
        let from_text = chrono::DateTime::<Utc>::from_timestamp(from, 0)
            .map(|t| t.to_rfc3339())
            .unwrap_or_default();
        let to_text = chrono::DateTime::<Utc>::from_timestamp(to, 0)
            .map(|t| t.to_rfc3339())
            .unwrap_or_default();
        tx.execute(
            "UPDATE cron_tasks SET last_status='skipped',last_error=?2,updated_at=?3 WHERE id=?1",
            params![
                id,
                format!("workflow_routine_slots_skipped: {slots} occurrence(s) after {from_text} up to {to_text}"),
                Utc::now().to_rfc3339()
            ],
        )
        .map_err(|e| e.to_string())?;
        commit_write(tx)
    }

    pub(crate) fn read_delivery_schedule(home: &Path, id: &str) -> Result<Option<CronTaskRow>, String> {
        use rusqlite::OpenFlags;
        verify_io()?;
        let path = home.join("cron_tasks.db");
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_file() => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            _ => return Err("scheduled delivery store unavailable".into()),
        }
        #[cfg(target_os = "macos")]
        let path = crate::fs_safe::sqlite::canonical_home(home)?.join("cron_tasks.db");
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW)
            .map_err(|e| e.to_string())?;
        read_cron_row(&conn, id)
    }

    /// Open (or create) the cron store at `<home>/cron_tasks.db` and initialize the schema.
    pub fn open(home_dir: &Path) -> Result<Self, String> {
        verify_io()?;
        let db_path = home_dir.join("cron_tasks.db");
        let conn = Connection::open(&db_path).map_err(|e| format!("open cron store: {e}"))?;
        Self::init_schema(&conn)?;
        info!(?db_path, "CronStore initialized");
        Ok(Self {
            conn: Mutex::new(conn),
            db_path,
        })
    }

    fn init_schema(conn: &Connection) -> Result<(), String> {
        verify_io()?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA busy_timeout=5000;

             CREATE TABLE IF NOT EXISTS cron_tasks (
                 id              TEXT PRIMARY KEY,
                 name            TEXT NOT NULL,
                 agent_id        TEXT NOT NULL DEFAULT 'default',
                 cron            TEXT NOT NULL,
                 task            TEXT NOT NULL,
                 enabled         INTEGER NOT NULL DEFAULT 1,
                 created_at      TEXT NOT NULL,
                 updated_at      TEXT NOT NULL,
                 last_run_at     TEXT,
                 last_status     TEXT,
                 last_error      TEXT,
                 run_count       INTEGER NOT NULL DEFAULT 0,
                 failure_count   INTEGER NOT NULL DEFAULT 0
             );

             CREATE INDEX IF NOT EXISTS idx_cron_tasks_enabled ON cron_tasks(enabled);
             CREATE INDEX IF NOT EXISTS idx_cron_tasks_name    ON cron_tasks(name);",
        )
        .map_err(|e| format!("init cron store schema: {e}"))?;
        conn.execute_batch("CREATE TABLE IF NOT EXISTS cron_workflow_bindings(cron_id TEXT PRIMARY KEY,
            activation_id TEXT NOT NULL,
            material_hash TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS cron_routine_cursors(cron_id TEXT NOT NULL,
            material_hash TEXT NOT NULL,cursor_unix INTEGER NOT NULL,PRIMARY KEY(cron_id,material_hash));
            CREATE TABLE IF NOT EXISTS cron_routine_skips(cron_id TEXT NOT NULL,material_hash TEXT NOT NULL,
            from_unix INTEGER NOT NULL,to_unix INTEGER NOT NULL,slots INTEGER NOT NULL,recorded_at TEXT NOT NULL,
            PRIMARY KEY(cron_id,material_hash,from_unix));
            -- Enabling a routine starts it from now: occurrences while it was
            -- disabled are not run late. Covers every writer of `enabled`.
            CREATE TRIGGER IF NOT EXISTS cron_routine_cursor_on_enable AFTER UPDATE OF enabled ON cron_tasks
            WHEN OLD.enabled=0 AND NEW.enabled=1 BEGIN
            UPDATE cron_routine_cursors SET cursor_unix=MAX(cursor_unix,CAST(strftime('%s','now') AS INTEGER))
            WHERE cron_id=NEW.id; END;")
            .map_err(|e| e.to_string())?;

        // A proof minted from a live routed turn may authorize one new Cron
        // record. Keep the binding after removal to prevent proof reuse.
        conn.execute_batch("CREATE TABLE IF NOT EXISTS cron_routed_sources_v1(
            cron_id TEXT PRIMARY KEY,
            proof TEXT NOT NULL UNIQUE,
            created_at TEXT NOT NULL,
            generation INTEGER NOT NULL DEFAULT 1
        );").map_err(|error| format!("init cron route sources: {error}"))?;

        // v1.8.22 migration — add notify_* columns for cron-result channel
        // delivery (issue #15). v1.8.23 adds cron_timezone for Level 2 of
        // issue #16. SQLite does not support IF NOT EXISTS on ALTER TABLE
        // ADD COLUMN, so we attempt each one and ignore the "duplicate
        // column name" error. All other errors propagate.
        // G3 (v1.36) migration — add event-trigger columns: trigger_kind
        // (time|condition|on_exit), condition_script, condition_state,
        // watch_command. Same idempotent ADD-COLUMN-ignore-duplicate loop.
        for col in [
            "notify_channel",
            "notify_chat_id",
            "notify_thread_id",
            "cron_timezone",
            "trigger_kind",
            "condition_script",
            "condition_state",
            "watch_command",
            "on_behalf_of",
            "created_by_user_id",
            "scoped_by_user_id",
            "notify_sender",
            "notify_origin",
            "last_delivery_status",
            "last_delivery_reason",
            "notify_origin_proof",
        ] {
            let sql = format!("ALTER TABLE cron_tasks ADD COLUMN {col} TEXT");
            if let Err(e) = conn.execute(&sql, []) {
                let msg = e.to_string();
                if !msg.contains("duplicate column name") {
                    return Err(format!("add column {col}: {msg}"));
                }
            }
        }
        conn.execute_batch("CREATE TABLE IF NOT EXISTS cron_creation_receipts (
            user_id TEXT NOT NULL, created_unix INTEGER NOT NULL);
            CREATE INDEX IF NOT EXISTS idx_cron_creation_receipts ON cron_creation_receipts(user_id,created_unix);
            CREATE INDEX IF NOT EXISTS idx_cron_scoped_creator ON cron_tasks(created_by_user_id,enabled);
            CREATE INDEX IF NOT EXISTS idx_cron_scoped_actor ON cron_tasks(scoped_by_user_id,enabled);
            CREATE INDEX IF NOT EXISTS idx_cron_scoped_principal ON cron_tasks(on_behalf_of,enabled);
            CREATE INDEX IF NOT EXISTS idx_cron_scoped_agent ON cron_tasks(agent_id,enabled);
            CREATE TRIGGER IF NOT EXISTS cron_routed_source_generation_v1 AFTER UPDATE ON cron_tasks
            WHEN OLD.enabled IS NOT NEW.enabled
                OR OLD.name IS NOT NEW.name
                OR OLD.agent_id IS NOT NEW.agent_id
                OR OLD.cron IS NOT NEW.cron
                OR OLD.task IS NOT NEW.task
                OR OLD.cron_timezone IS NOT NEW.cron_timezone
                OR OLD.trigger_kind IS NOT NEW.trigger_kind
                OR OLD.condition_script IS NOT NEW.condition_script
                OR OLD.watch_command IS NOT NEW.watch_command
                OR OLD.notify_channel IS NOT NEW.notify_channel
                OR OLD.notify_chat_id IS NOT NEW.notify_chat_id
                OR OLD.notify_thread_id IS NOT NEW.notify_thread_id
                OR OLD.notify_sender IS NOT NEW.notify_sender
                OR OLD.notify_origin IS NOT NEW.notify_origin
                OR OLD.notify_origin_proof IS NOT NEW.notify_origin_proof
                OR OLD.on_behalf_of IS NOT NEW.on_behalf_of
                OR OLD.created_by_user_id IS NOT NEW.created_by_user_id
                OR OLD.scoped_by_user_id IS NOT NEW.scoped_by_user_id
            BEGIN
                UPDATE cron_routed_sources_v1 SET generation=generation+1 WHERE cron_id=OLD.id;
            END;")
            .map_err(|e| e.to_string())?;
        queue::init_schema(conn)?;
        Ok(())
    }

    // ── Reads ─────────────────────────────────────────────────────────

    /// The owner and finite grant set are SQL predicates, never post-read filters.
    pub async fn list_isolated(&self, agent: &str, ids: &[String], enabled_only: bool)
        -> Result<Vec<CronTaskRow>, String> {
        verify_io()?;
        if ids.len() > 128 || ids.iter().any(|id| id.is_empty()) {
            return Err("invalid finite cron selection".into());
        }
        if ids.is_empty() { return Ok(Vec::new()); }
        let conn = self.conn.lock().await;
        verify_io()?;
        let placeholders = (0..ids.len()).map(|_| "?").collect::<Vec<_>>().join(",");
        let sql = format!("SELECT id, name, agent_id, cron, task, enabled,
            created_at, updated_at, last_run_at, last_status, last_error, run_count, failure_count,
            notify_channel, notify_chat_id, notify_thread_id, cron_timezone, trigger_kind,
            condition_script, condition_state, watch_command, on_behalf_of, created_by_user_id, scoped_by_user_id, notify_sender, notify_origin, last_delivery_status, last_delivery_reason, notify_origin_proof FROM cron_tasks
            WHERE agent_id=? AND (?=0 OR enabled=1) AND id IN ({placeholders}) ORDER BY created_at ASC");
        let mut values = vec![rusqlite::types::Value::Text(agent.to_owned()),
            rusqlite::types::Value::Integer(i64::from(enabled_only))];
        values.extend(ids.iter().cloned().map(rusqlite::types::Value::Text));
        let mut statement = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = statement.query_map(rusqlite::params_from_iter(values), row_to_cron_task)
            .map_err(|e| e.to_string())?.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;
        verify_io()?;
        Ok(rows)
    }

    pub async fn list_all(&self) -> Result<Vec<CronTaskRow>, String> {
        let conn = self.conn.lock().await;
        verify_io()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, name, agent_id, cron, task, enabled,
                        created_at, updated_at, last_run_at, last_status, last_error,
                        run_count, failure_count,
                        notify_channel, notify_chat_id, notify_thread_id,
                        cron_timezone,
                        trigger_kind, condition_script, condition_state, watch_command, on_behalf_of, created_by_user_id, scoped_by_user_id, notify_sender, notify_origin, last_delivery_status, last_delivery_reason, notify_origin_proof
                 FROM cron_tasks
                 ORDER BY created_at ASC",
            )
            .map_err(|e| format!("prepare list_all: {e}"))?;
        let rows = stmt
            .query_map([], row_to_cron_task)
            .map_err(|e| format!("query list_all: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("collect list_all: {e}"))?;
        Ok(rows)
    }

    pub async fn list_enabled(&self) -> Result<Vec<CronTaskRow>, String> {
        let conn = self.conn.lock().await;
        verify_io()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, name, agent_id, cron, task, enabled,
                        created_at, updated_at, last_run_at, last_status, last_error,
                        run_count, failure_count,
                        notify_channel, notify_chat_id, notify_thread_id,
                        cron_timezone,
                        trigger_kind, condition_script, condition_state, watch_command, on_behalf_of, created_by_user_id, scoped_by_user_id, notify_sender, notify_origin, last_delivery_status, last_delivery_reason, notify_origin_proof
                 FROM cron_tasks
                 WHERE enabled = 1
                 ORDER BY created_at ASC",
            )
            .map_err(|e| format!("prepare list_enabled: {e}"))?;
        let rows = stmt
            .query_map([], row_to_cron_task)
            .map_err(|e| format!("query list_enabled: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("collect list_enabled: {e}"))?;
        Ok(rows)
    }

    pub async fn get(&self, id: &str) -> Result<Option<CronTaskRow>, String> {
        let conn = self.conn.lock().await;
        verify_io()?;
        read_cron_row(&conn, id)
    }

    pub async fn get_by_name(&self, name: &str) -> Result<Option<CronTaskRow>, String> {
        let conn = self.conn.lock().await;
        verify_io()?;
        let row = conn
            .query_row(
                "SELECT id, name, agent_id, cron, task, enabled,
                        created_at, updated_at, last_run_at, last_status, last_error,
                        run_count, failure_count,
                        notify_channel, notify_chat_id, notify_thread_id,
                        cron_timezone,
                        trigger_kind, condition_script, condition_state, watch_command, on_behalf_of, created_by_user_id, scoped_by_user_id, notify_sender, notify_origin, last_delivery_status, last_delivery_reason, notify_origin_proof
                 FROM cron_tasks WHERE name = ?1 LIMIT 1",
                params![name],
                row_to_cron_task,
            )
            .optional()
            .map_err(|e| format!("get_by_name: {e}"))?;
        Ok(row)
    }

    // ── Writes ────────────────────────────────────────────────────────

    /// Insert a new row. Fails if `id` already exists.
    pub async fn insert(&self, row: &CronTaskRow) -> Result<(), String> {
        let route_proof = self.verified_creation_route(row);
        let mut guard = self.conn.lock().await;
        let tx = begin_write(&mut guard)?;
        // F6h writer gate (protected mode only): no schedule for a tombstoned label.
        crate::isolation_label_stores::check_label_writable_at(&tx, &row.agent_id)?;
        scoped::check_write(&tx, row)?;
        scoped::record_creation(&tx, row, None)?;
        insert_cron_row(&tx, row)?;
        if let Some(proof) = route_proof {
            tx.execute(
                "INSERT INTO cron_routed_sources_v1(cron_id,proof,created_at) VALUES (?1,?2,?3)",
                params![row.id, proof, row.created_at],
            ).map_err(|_| "could not bind the verified Cron source")?;
        }
        commit_write(tx)
    }

    fn verified_creation_route(&self, row: &CronTaskRow) -> Option<String> {
        if row.notify_channel.as_deref() != Some("googlechat") { return None; }
        let home = self.db_path.parent()?;
        let recipient = duduclaw_core::recipient_policy::channel_recipient(
            "googlechat", row.notify_chat_id.as_deref()?,
        )?;
        let (proof, route) = crate::recipient_guard::origin::verify_scheduled_route(
            home, &row.agent_id, &recipient, row.notify_origin_proof.as_deref(),
        ).ok()?;
        (row.notify_origin.as_deref() == Some(recipient.as_str())
            && row.on_behalf_of.as_deref() == Some(format!("user:{}", proof.user_id).as_str())
            && row.notify_thread_id.as_deref().is_none_or(|thread| {
                crate::googlechat_conversation::thread_from_session(route.conversation()) == Some(thread)
            })).then_some(proof.id)
    }

    pub(crate) async fn has_routed_source(&self, id: &str) -> Result<bool, String> {
        let conn = self.conn.lock().await;
        verify_io()?;
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM cron_routed_sources_v1 WHERE cron_id=?1)",
            [id], |record| record.get(0),
        ).map_err(|error| format!("read cron route source: {error}"))
    }

    pub(crate) async fn routed_source_generation(&self, row: &CronTaskRow) -> Result<Option<i64>, String> {
        let Some(proof) = row.notify_origin_proof.as_deref() else { return Ok(None); };
        let conn = self.conn.lock().await;
        verify_io()?;
        conn.query_row(
            "SELECT generation FROM cron_routed_sources_v1 WHERE cron_id=?1 AND proof=?2 AND created_at=?3",
            params![row.id, proof, row.created_at], |record| record.get(0),
        ).optional().map_err(|error| format!("read cron route source: {error}"))
    }

    pub(crate) async fn insert_scoped(&self, row: &CronTaskRow) -> Result<(), String> {
        if !scoped::requires_admission(row) { return Err("Automation actor is required".into()); }
        self.insert(row).await
    }

    /// Employee edits compare the whole authorized snapshot in one write transaction.
    /// This also refuses a concurrent workflow binding or owner reassignment.
    pub(crate) async fn edit_scoped(&self, expected: &CronTaskRow, changed: Option<&CronTaskRow>) -> Result<bool, String> {
        self.edit_scoped_inner(expected, changed, None).await
    }

    pub(crate) async fn edit_admin_ai(&self, expected: &CronTaskRow, changed: Option<&CronTaskRow>, expected_hash: &str) -> Result<bool, String> {
        self.edit_scoped_inner(expected, changed, Some(expected_hash)).await
    }

    async fn edit_scoped_inner(&self, expected: &CronTaskRow, changed: Option<&CronTaskRow>, expected_hash: Option<&str>) -> Result<bool, String> {
        let mut conn = self.conn.lock().await;
        let tx = begin_write(&mut conn)?;
        let current = tx.query_row(
            "SELECT id,name,agent_id,cron,task,enabled,created_at,updated_at,last_run_at,last_status,last_error,
             run_count,failure_count,notify_channel,notify_chat_id,notify_thread_id,cron_timezone,
             trigger_kind,condition_script,condition_state,watch_command,on_behalf_of,created_by_user_id,scoped_by_user_id, notify_sender, notify_origin, last_delivery_status, last_delivery_reason, notify_origin_proof FROM cron_tasks WHERE id=?1",
            params![expected.id], row_to_cron_task,
        ).optional().map_err(|e| e.to_string())?;
        let Some(current) = current else { return Ok(false) };
        if let Some(expected_hash) = expected_hash {
            let actual = crate::admin_ai::proposal::hash_schedule(&current)
                .map_err(|_| crate::admin_ai::proposal::STALE.to_string())?;
            if actual != expected_hash { return Ok(false); }
        }
        if serde_json::to_value(&current).map_err(|e| e.to_string())?
            != serde_json::to_value(expected).map_err(|e| e.to_string())? { return Ok(false); }
        let bound: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM cron_workflow_bindings WHERE cron_id=?1)",
            params![expected.id], |r| r.get(0)).map_err(|e| e.to_string())?;
        if bound { return Ok(false); }
        if let Some(row) = changed {
            if row.id != current.id || row.agent_id != current.agent_id || row.created_by_user_id != current.created_by_user_id {
                return Err("Automation identity cannot change".into());
            }
            // F6h writer gate: a tombstoned label's schedule stays as paused.
            crate::isolation_label_stores::check_label_writable_at(&tx, &row.agent_id)?;
            if expected_hash.is_some() {
                // Includes timezone in the same transaction as the approved edit.
                Self::persist_edit(&tx, &current, row)?;
            } else {
                scoped::check_transition(&tx, &current, row)?;
                crate::approval::standing_send::lifecycle::invalidate_source(&tx, "cron", &current.id)?;
                tx.execute("UPDATE cron_tasks SET name=?2,cron=?3,task=?4,enabled=?5,on_behalf_of=?6,updated_at=?7,scoped_by_user_id=?8 WHERE id=?1",
                    params![expected.id,row.name,row.cron,row.task,row.enabled,row.on_behalf_of,Utc::now().to_rfc3339(),row.scoped_by_user_id])
                    .map_err(|e| e.to_string())?;
                if current.enabled && !row.enabled {
                    queue::cancel_queued_for_task_in_tx(&tx, &row.id, Utc::now().timestamp(), "task_disabled")?;
                }
            }
            if !scoped::requires_admission(row) || scoped::validate_scoped_schedule(row).is_ok() { Self::clear_scoped_schedule_skip_in_transaction(&tx, &row.id)?; }
        } else {
            crate::approval::standing_send::lifecycle::invalidate_source(&tx, "cron", &current.id)?;
            queue::cancel_queued_for_task_in_tx(&tx, &current.id, Utc::now().timestamp(), "task_deleted")?;
            tx.execute("DELETE FROM cron_tasks WHERE id=?1", params![expected.id]).map_err(|e| e.to_string())?;
        }
        commit_write(tx)?;
        Ok(true)
    }

    pub(crate) fn row_in_transaction(conn: &Connection, id: &str) -> Result<Option<CronTaskRow>, String> {
        conn.query_row(
            "SELECT id,name,agent_id,cron,task,enabled,created_at,updated_at,last_run_at,last_status,last_error,
             run_count,failure_count,notify_channel,notify_chat_id,notify_thread_id,cron_timezone,
             trigger_kind,condition_script,condition_state,watch_command,on_behalf_of,created_by_user_id,scoped_by_user_id, notify_sender, notify_origin, last_delivery_status, last_delivery_reason, notify_origin_proof
             FROM cron_tasks WHERE id=?1", params![id], row_to_cron_task,
        ).optional().map_err(|e| e.to_string())
    }

    fn persist_edit(conn: &Connection, before: &CronTaskRow, row: &CronTaskRow) -> Result<(), String> {
        scoped::check_transition(conn, before, row)?;
        if crate::execution_source::cron(before) != crate::execution_source::cron(row) || before.enabled != row.enabled {
            crate::approval::standing_send::lifecycle::invalidate_source(conn, "cron", &before.id)?;
        }
        conn.execute(
            "UPDATE cron_tasks SET name=?2,agent_id=?3,cron=?4,task=?5,enabled=?6,
             notify_channel=?7,notify_chat_id=?8,notify_thread_id=?9,cron_timezone=?10,
             trigger_kind=?11,condition_script=?12,watch_command=?13,on_behalf_of=?14,updated_at=?15,notify_origin=CASE WHEN agent_id=?3 THEN notify_origin ELSE NULL END,
             notify_origin_proof=CASE WHEN agent_id=?3 THEN notify_origin_proof ELSE NULL END WHERE id=?1",
            params![row.id,row.name,row.agent_id,row.cron,row.task,row.enabled,row.notify_channel,
                row.notify_chat_id,row.notify_thread_id,row.cron_timezone,row.trigger_kind,
                row.condition_script,row.watch_command,row.on_behalf_of,Utc::now().to_rfc3339()],
        ).map_err(|e| e.to_string())?;
        if before.enabled && !row.enabled {
            queue::cancel_queued_for_task_in_tx(conn, &row.id, Utc::now().timestamp(), "task_disabled")?;
        }
        if !scoped::requires_admission(row) || scoped::validate_scoped_schedule(row).is_ok() { Self::clear_scoped_schedule_skip_in_transaction(conn, &row.id)?; }
        Ok(())
    }

    /// Every public configuration writer reloads, checks and writes under the
    /// same RESERVED lock. A rejected mutation rolls back its quota receipt too.
    async fn edit_row(&self, id: &str, change: impl FnOnce(&mut CronTaskRow)) -> Result<bool, String> {
        let mut conn = self.conn.lock().await;
        let tx = begin_write(&mut conn)?;
        let Some(before) = Self::row_in_transaction(&tx, id)? else { return Ok(false) };
        let mut row = before.clone();
        change(&mut row);
        Self::persist_edit(&tx, &before, &row)?;
        commit_write(tx)?;
        Ok(true)
    }

    pub async fn update_fields(
        &self, id: &str, name: &str, agent_id: &str, cron: &str, task: &str, enabled: bool,
    ) -> Result<bool, String> {
        self.update_fields_with_principal(id, name, agent_id, cron, task, enabled, None, None).await
    }

    pub async fn update_fields_with_notify(
        &self, id: &str, name: &str, agent_id: &str, cron: &str, task: &str, enabled: bool,
        notify_channel: Option<&str>, notify_chat_id: Option<&str>, notify_thread_id: Option<&str>,
    ) -> Result<bool, String> {
        self.update_fields_with_principal(id, name, agent_id, cron, task, enabled,
            Some((notify_channel, notify_chat_id, notify_thread_id)), None).await
    }

    /// An absent host retains the stored human origin instead of erasing it.
    pub async fn update_fields_with_principal(
        &self, id: &str, name: &str, agent_id: &str, cron: &str, task: &str, enabled: bool,
        notify: Option<(Option<&str>, Option<&str>, Option<&str>)>, principal: Option<&str>,
    ) -> Result<bool, String> {
        self.edit_row(id, |row| {
            row.name = name.into(); row.agent_id = agent_id.into(); row.cron = cron.into();
            row.task = task.into(); row.enabled = enabled;
            if let Some(principal) = principal { row.on_behalf_of = Some(principal.into()); }
            if let Some((channel, chat, thread)) = notify {
                row.notify_channel = channel.map(str::to_owned);
                row.notify_chat_id = chat.map(str::to_owned);
                row.notify_thread_id = thread.map(str::to_owned);
            }
        }).await
    }

    pub async fn set_enabled_with_principal(
        &self, id: &str, enabled: bool, principal: Option<&str>,
    ) -> Result<bool, String> {
        self.edit_row(id, |row| {
            row.enabled = enabled;
            if let Some(principal) = principal { row.on_behalf_of = Some(principal.into()); }
        }).await
    }

    /// Update just the `cron_timezone` column. Pass `None` to clear it
    /// (which reverts the row to UTC / legacy semantics).
    pub async fn update_cron_timezone(&self, id: &str, cron_timezone: Option<&str>) -> Result<bool, String> {
        self.edit_row(id, |row| row.cron_timezone = cron_timezone.map(str::to_owned)).await
    }

    pub async fn update_trigger(
        &self, id: &str, trigger_kind: &str, condition_script: Option<&str>, watch_command: Option<&str>,
    ) -> Result<bool, String> {
        self.edit_row(id, |row| {
            row.trigger_kind = trigger_kind.into();
            row.condition_script = condition_script.map(str::to_owned);
            row.watch_command = watch_command.map(str::to_owned);
        }).await
    }

    /// Persist the condition state carried across evaluations. Rejects state
    /// larger than [`crate::condition_eval::MAX_STATE_BYTES`] (fail-closed —
    /// the caller logs and skips the writeback). Pass `None` to clear it.
    pub async fn update_condition_state(
        &self,
        id: &str,
        condition_state: Option<&str>,
    ) -> Result<bool, String> {
        if let Some(s) = condition_state {
            if s.len() > crate::condition_eval::MAX_STATE_BYTES {
                return Err(format!(
                    "condition_state {} bytes exceeds {}-byte cap",
                    s.len(),
                    crate::condition_eval::MAX_STATE_BYTES
                ));
            }
        }
        let now = Utc::now().to_rfc3339();
        let mut guard = self.conn.lock().await;
        let conn = begin_write(&mut guard)?;
        let changed = conn
            .execute(
                "UPDATE cron_tasks
                 SET condition_state = ?2, updated_at = ?3
                 WHERE id = ?1",
                params![id, condition_state, now],
            )
            .map_err(|e| format!("update_condition_state: {e}"))?;
        commit_write(conn)?;
        Ok(changed > 0)
    }

    /// Update the `notify_*` routing fields of a task. Pass `None` to clear a field.
    pub async fn update_notify(
        &self,
        id: &str,
        notify_channel: Option<&str>,
        notify_chat_id: Option<&str>,
        notify_thread_id: Option<&str>,
    ) -> Result<bool, String> {
        self.edit_row(id, |row| {
            row.notify_channel = notify_channel.map(str::to_owned);
            row.notify_chat_id = notify_chat_id.map(str::to_owned);
            row.notify_thread_id = notify_thread_id.map(str::to_owned);
        }).await
    }

    pub async fn set_enabled(&self, id: &str, enabled: bool) -> Result<bool, String> {
        self.set_enabled_with_principal(id, enabled, None).await
    }

    pub async fn set_enabled_by_name(&self, name: &str, enabled: bool) -> Result<bool, String> {
        let mut conn = self.conn.lock().await;
        let tx = begin_write(&mut conn)?;
        let ids = tx.prepare("SELECT id FROM cron_tasks WHERE name=?1").map_err(|e| e.to_string())?
            .query_map(params![name], |r| r.get::<_, String>(0)).map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;
        for id in &ids {
            let before = Self::row_in_transaction(&tx, id)?.ok_or("Automation disappeared")?;
            let mut row = before.clone();
            row.enabled = enabled;
            Self::persist_edit(&tx, &before, &row)?;
        }
        commit_write(tx)?;
        Ok(!ids.is_empty())
    }

    pub async fn delete(&self, id: &str) -> Result<bool, String> {
        let mut guard = self.conn.lock().await;
        let conn = begin_write(&mut guard)?;
        crate::approval::standing_send::lifecycle::invalidate_source(&conn, "cron", id)?;
        queue::cancel_queued_for_task_in_tx(&conn, id, Utc::now().timestamp(), "task_deleted")?;
        let changed = conn
            .execute("DELETE FROM cron_tasks WHERE id = ?1", params![id])
            .map_err(|e| format!("delete cron task: {e}"))?;
        commit_write(conn)?;
        Ok(changed > 0)
    }

    pub async fn delete_by_name(&self, name: &str) -> Result<bool, String> {
        let mut guard = self.conn.lock().await;
        let conn = begin_write(&mut guard)?;
        let ids = conn.prepare("SELECT id FROM cron_tasks WHERE name=?1").map_err(|e| e.to_string())?
            .query_map([name], |r| r.get::<_, String>(0)).map_err(|e| e.to_string())?
            .collect::<rusqlite::Result<Vec<_>>>().map_err(|e| e.to_string())?;
        let now_unix = Utc::now().timestamp();
        for id in ids {
            crate::approval::standing_send::lifecycle::invalidate_source(&conn, "cron", &id)?;
            queue::cancel_queued_for_task_in_tx(&conn, &id, now_unix, "task_deleted")?;
        }
        let changed = conn
            .execute("DELETE FROM cron_tasks WHERE name = ?1", params![name])
            .map_err(|e| format!("delete_by_name: {e}"))?;
        commit_write(conn)?;
        Ok(changed > 0)
    }

    /// A due occurrence deliberately skipped by the operator is not a failed run.
    pub async fn record_autonomy_skip(&self, id: &str, reason: &str) -> Result<(), String> {
        let mut guard = self.conn.lock().await;
        let conn = begin_write(&mut guard)?;
        conn.execute(
            "UPDATE cron_tasks SET last_run_at=?2,last_status='skipped',last_error=?3,updated_at=?2 WHERE id=?1",
            params![id, Utc::now().to_rfc3339(), reason],
        ).map_err(|e| format!("record_autonomy_skip: {e}"))?;
        commit_write(conn)?;
        Ok(())
    }

    /// A human-origin row the scheduler refuses to run (timezone or cadence
    /// outside the member rules). Writes only when the stored status/reason
    /// differ, so a refused row is written once, not on every tick.
    /// `last_run_at` is left alone: nothing ran. Returns whether it wrote.
    pub(crate) async fn record_scoped_schedule_skip(&self, id: &str, reason: &str) -> Result<bool, String> {
        let mut guard = self.conn.lock().await;
        let conn = begin_write(&mut guard)?;
        let changed = conn.execute(
            "UPDATE cron_tasks SET last_status='skipped',last_error=?2,updated_at=?3
             WHERE id=?1 AND (last_status IS NOT 'skipped' OR last_error IS NOT ?2)",
            params![id, reason, Utc::now().to_rfc3339()],
        ).map_err(|e| format!("record_scoped_schedule_skip: {e}"))?;
        commit_write(conn)?;
        Ok(changed > 0)
    }

    /// Clear only our admission sentinel; preserve run history and other skip reasons.
    fn clear_scoped_schedule_skip_in_transaction(conn: &Connection, id: &str) -> Result<bool, String> {
        let changed = conn.execute(
            "UPDATE cron_tasks SET last_status=NULL,last_error=NULL
             WHERE id=?1 AND last_status='skipped' AND last_error=?2",
            params![id, crate::cron_scheduler::SCOPED_SCHEDULE_SKIPPED],
        ).map_err(|e| format!("clear_scoped_schedule_skip: {e}"))?;
        Ok(changed > 0)
    }

    pub(crate) async fn clear_scoped_schedule_skip(&self, id: &str) -> Result<bool, String> {
        let mut guard = self.conn.lock().await;
        let conn = begin_write(&mut guard)?;
        let changed = Self::clear_scoped_schedule_skip_in_transaction(&conn, id)?;
        commit_write(conn)?;
        Ok(changed)
    }

    /// A question pauses one attempt; it is neither a delivered result nor a
    /// successful/failed completed run, so counters are unchanged.
    pub(crate) async fn record_awaiting_reply(&self, id: &str) -> Result<(), String> {
        let mut guard = self.conn.lock().await;
        let conn = begin_write(&mut guard)?;
        conn.execute("UPDATE cron_tasks SET last_run_at=?2,last_status='awaiting_reply',
            last_error=NULL,last_delivery_status=NULL,last_delivery_reason=NULL WHERE id=?1",
            params![id, Utc::now().to_rfc3339()]).map_err(|e| e.to_string())?;
        commit_write(conn)
    }

    /// Record the outcome of a firing. Bumps `run_count` and (on failure) `failure_count`.
    pub async fn record_run(
        &self,
        id: &str,
        success: bool,
        error: Option<&str>,
    ) -> Result<(), String> {
        self.record_run_with_delivery(id, success, error, None).await
    }

    pub async fn record_run_with_delivery(
        &self, id: &str, success: bool, error: Option<&str>, delivery: Option<DeliveryOutcome>,
    ) -> Result<(), String> {
        let (delivery_status, delivery_reason) = match delivery {
            Some(DeliveryOutcome::Delivered) => (Some("delivered"), None),
            Some(DeliveryOutcome::Failed) => (Some("delivery_failed"), Some("notification_delivery_failed")),
            Some(DeliveryOutcome::Refused(code)) => (Some("delivery_refused"), Some(code)),
            None => (None, None),
        };
        let now = Utc::now().to_rfc3339();
        let status = if success { "success" } else { "failure" };
        let mut guard = self.conn.lock().await;
        let conn = begin_write(&mut guard)?;
        conn.execute(
            "UPDATE cron_tasks
             SET last_run_at = ?2,
                 last_status = ?3,
                 last_error = ?4,
                 last_delivery_status = ?6,
                 last_delivery_reason = ?7,
                 run_count = run_count + 1,
                 failure_count = failure_count + CASE WHEN ?5 = 1 THEN 0 ELSE 1 END
             WHERE id = ?1",
            params![id, now, status, error, if success { 1 } else { 0 }, delivery_status, delivery_reason],
        )
        .map_err(|e| format!("record_run: {e}"))?;
        commit_write(conn)?;
        Ok(())
    }

    // ── Migration ─────────────────────────────────────────────────────

    /// One-shot migration from the legacy `cron_tasks.jsonl` file. Skips rows
    /// whose `id` already exists in the DB. On success, renames the file to
    /// `cron_tasks.jsonl.migrated` so the migration does not re-run.
    ///
    /// Returns the number of rows inserted.
    pub async fn migrate_from_jsonl(&self, home_dir: &Path) -> Result<usize, String> {
        verify_io()?;
        let jsonl_path = home_dir.join("cron_tasks.jsonl");
        if !jsonl_path.exists() {
            return Ok(0);
        }

        let content = tokio::fs::read_to_string(&jsonl_path)
            .await
            .map_err(|e| format!("read cron_tasks.jsonl: {e}"))?;

        let mut migrated = 0usize;
        for (lineno, line) in content.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let value: serde_json::Value = match serde_json::from_str(line) {
                Ok(v) => v,
                Err(e) => {
                    warn!(line = lineno + 1, "skip invalid jsonl line: {e}");
                    continue;
                }
            };

            let id = value
                .get("id")
                .and_then(|v| v.as_str())
                .map(String::from)
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            let name = value
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("unnamed")
                .to_string();
            let agent_id = value
                .get("agent_id")
                .and_then(|v| v.as_str())
                .unwrap_or("default")
                .to_string();
            let cron = value
                .get("cron")
                .or_else(|| value.get("schedule"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let task = value
                .get("task")
                .or_else(|| value.get("description"))
                .or_else(|| value.get("action"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let enabled = value
                .get("enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let created_at = value
                .get("created_at")
                .and_then(|v| v.as_str())
                .map(String::from)
                .unwrap_or_else(|| Utc::now().to_rfc3339());

            if cron.is_empty() || task.is_empty() {
                warn!(line = lineno + 1, id = %id, "skip row with empty cron/task");
                continue;
            }

            // Skip if this id already exists in the DB — makes migration idempotent.
            if self.get(&id).await.map_err(|e| e)?.is_some() {
                continue;
            }

            let notify_channel = value
                .get("notify_channel")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(String::from);
            let notify_chat_id = value
                .get("notify_chat_id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(String::from);
            let notify_thread_id = value
                .get("notify_thread_id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(String::from);
            let cron_timezone = value
                .get("cron_timezone")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(String::from);

            let row = CronTaskRow {
                id,
                name,
                agent_id,
                cron,
                task,
                enabled,
                created_at: created_at.clone(),
                updated_at: created_at,
                last_run_at: None,
                last_status: None,
                last_error: None,
                run_count: 0,
                failure_count: 0,
                notify_channel,
                notify_chat_id,
                notify_thread_id,
                cron_timezone,
                on_behalf_of: None,
                created_by_user_id: None,
                scoped_by_user_id: None,
                notify_sender: None,
                notify_origin: None,
                last_delivery_status: None,
                last_delivery_reason: None,
                notify_origin_proof: None,
                trigger_kind: value
                    .get("trigger_kind")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("time")
                    .to_string(),
                condition_script: value
                    .get("condition_script")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(String::from),
                condition_state: value
                    .get("condition_state")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(String::from),
                watch_command: value
                    .get("watch_command")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(String::from),
            };
            if let Err(e) = self.insert(&row).await {
                warn!(id = %row.id, "failed to migrate row: {e}");
                continue;
            }
            migrated += 1;
        }

        // Rename the file so we don't re-migrate on next startup.
        let archive = home_dir.join("cron_tasks.jsonl.migrated");
        verify_io()?;
        if let Err(e) = tokio::fs::rename(&jsonl_path, &archive).await {
            warn!("failed to archive legacy cron_tasks.jsonl: {e}");
        } else {
            info!(
                migrated,
                "legacy cron_tasks.jsonl migrated to SQLite and archived"
            );
        }

        Ok(migrated)
    }
}

fn begin_write(conn: &mut Connection) -> Result<rusqlite::Transaction<'_>, String> {
    verify_io()?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    verify_io()?;
    Ok(tx)
}

fn commit_write(tx: rusqlite::Transaction<'_>) -> Result<(), String> {
    verify_io()?;
    tx.commit().map_err(|e| e.to_string())
}

fn verify_io() -> Result<(), String> {
    duduclaw_mcp_boundary::io_authority::verify_before_io()
        .map_err(|_| "cron authority unavailable".to_owned())
}

fn read_cron_row(conn: &Connection, id: &str) -> Result<Option<CronTaskRow>, String> {
    conn.query_row(
        "SELECT id, name, agent_id, cron, task, enabled,
                        created_at, updated_at, last_run_at, last_status, last_error,
                        run_count, failure_count,
                        notify_channel, notify_chat_id, notify_thread_id,
                        cron_timezone,
                        trigger_kind, condition_script, condition_state, watch_command, on_behalf_of, created_by_user_id, scoped_by_user_id, notify_sender, notify_origin, last_delivery_status, last_delivery_reason, notify_origin_proof
                 FROM cron_tasks WHERE id = ?1",
        [id], row_to_cron_task,
    ).optional().map_err(|e| format!("get cron task: {e}"))
}

pub(crate) fn row_to_cron_task(row: &rusqlite::Row<'_>) -> rusqlite::Result<CronTaskRow> {
    let enabled_int: i64 = row.get(5)?;
    Ok(CronTaskRow {
        id: row.get(0)?,
        name: row.get(1)?,
        agent_id: row.get(2)?,
        cron: row.get(3)?,
        task: row.get(4)?,
        enabled: enabled_int != 0,
        created_at: row.get(6)?,
        updated_at: row.get(7)?,
        last_run_at: row.get(8)?,
        last_status: row.get(9)?,
        last_error: row.get(10)?,
        run_count: row.get(11)?,
        failure_count: row.get(12)?,
        notify_channel: row.get(13)?,
        notify_chat_id: row.get(14)?,
        notify_thread_id: row.get(15)?,
        cron_timezone: row.get(16)?,
        // Legacy rows predate these columns; NULL → "time" keeps the
        // default (schedule-only) trigger behaviour.
        trigger_kind: row
            .get::<_, Option<String>>(17)?
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "time".to_string()),
        condition_script: row.get(18)?,
        condition_state: row.get(19)?,
        watch_command: row.get(20)?,
        on_behalf_of: row.get(21)?,
        created_by_user_id: row.get(22)?,
        scoped_by_user_id: row.get(23)?,
        notify_sender: row.get(24)?,
        notify_origin: row.get(25)?,
        last_delivery_status: row.get(26)?,
        last_delivery_reason: row.get(27)?,
        notify_origin_proof: row.get(28)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn delivery_schedule_accepts_system_alias_and_refuses_user_symlinks() {
        use std::os::unix::fs::symlink;

        let home = tempfile::tempdir_in("/tmp").unwrap();
        let database = home.path().join("cron_tasks.db");
        let store = CronStore::open(home.path()).unwrap();
        let row = CronTaskRow::new(
            "test".into(),
            "Test Task".into(),
            "worker".into(),
            "0 9 * * *".into(),
            "report".into(),
        );
        store.insert(&row).await.unwrap();
        assert_eq!(
            CronStore::read_delivery_schedule(home.path(), &row.id)
                .unwrap()
                .unwrap()
                .id,
            row.id
        );
        drop(store);

        let link = home.path().join("linked-home");
        symlink(home.path(), &link).unwrap();
        assert!(CronStore::read_delivery_schedule(&link, &row.id).is_err());

        let target = home.path().join("real-cron.db");
        std::fs::rename(&database, &target).unwrap();
        symlink(&target, &database).unwrap();
        assert!(CronStore::read_delivery_schedule(home.path(), &row.id).is_err());
    }

    #[tokio::test]
    async fn principal_migration_preserves_old_rows_and_survives_reopen() {
        let dir = tempdir().unwrap();
        let conn = Connection::open(dir.path().join("cron_tasks.db")).unwrap();
        // The oldest supported table, before any additive migrations.
        conn.execute_batch("CREATE TABLE cron_tasks (
            id TEXT PRIMARY KEY,name TEXT NOT NULL,agent_id TEXT NOT NULL DEFAULT 'default',
            cron TEXT NOT NULL,task TEXT NOT NULL,enabled INTEGER NOT NULL DEFAULT 1,
            created_at TEXT NOT NULL,updated_at TEXT NOT NULL,last_run_at TEXT,last_status TEXT,
            last_error TEXT,run_count INTEGER NOT NULL DEFAULT 0,failure_count INTEGER NOT NULL DEFAULT 0);
            INSERT INTO cron_tasks(id,name,cron,task,created_at,updated_at)
            VALUES('legacy','legacy','0 9 * * *','work','old','old');").unwrap();
        drop(conn);
        let store = CronStore::open(dir.path()).unwrap();
        assert_eq!(store.get("legacy").await.unwrap().unwrap().on_behalf_of, None);
        let mut row = CronTaskRow::new("carried".into(), "carried".into(), "worker".into(),
            "0 9 * * *".into(), "report".into());
        row.on_behalf_of = Some("user:employee".into());
        store.insert(&row).await.unwrap();
        store.update_fields_with_principal("legacy", "new", "worker", &row.cron, "new", true,
            Some((Some("telegram"), Some("chat"), None)), Some("user:employee")).await.unwrap();
        // A background writer cannot clear the human origin.
        store.update_fields_with_principal("legacy", "newer", "worker", &row.cron, "newer", false,
            None, None).await.unwrap();
        store.set_enabled_with_principal("legacy", true, None).await.unwrap();
        drop(store);
        let reopened = CronStore::open(dir.path()).unwrap();
        for row in reopened.list_all().await.unwrap() {
            assert_eq!(row.on_behalf_of.as_deref(), Some("user:employee"));
        }
        let row = reopened.get_by_name("newer").await.unwrap().unwrap();
        assert_eq!(row.notify_channel.as_deref(), Some("telegram"));
        assert_eq!(row.notify_chat_id.as_deref(), Some("chat"));
        assert!(row.enabled);
        assert_eq!(reopened.list_enabled().await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn insert_list_update_delete_roundtrip() {
        let dir = tempdir().unwrap();
        let store = CronStore::open(dir.path()).unwrap();

        let row = CronTaskRow::new(
            "t1".into(),
            "Test Task".into(),
            "agnes".into(),
            "0 9 * * *".into(),
            "say hello".into(),
        );
        store.insert(&row).await.unwrap();

        let all = store.list_all().await.unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].name, "Test Task");

        store
            .update_fields("t1", "Renamed", "agnes", "0 10 * * *", "say hi", true)
            .await
            .unwrap();
        let got = store.get("t1").await.unwrap().unwrap();
        assert_eq!(got.name, "Renamed");
        assert_eq!(got.cron, "0 10 * * *");

        store.set_enabled("t1", false).await.unwrap();
        let enabled = store.list_enabled().await.unwrap();
        assert!(enabled.is_empty());

        store.record_run("t1", false, Some("boom")).await.unwrap();
        let got = store.get("t1").await.unwrap().unwrap();
        assert_eq!(got.run_count, 1);
        assert_eq!(got.failure_count, 1);
        assert_eq!(got.last_status.as_deref(), Some("failure"));

        assert!(store.delete("t1").await.unwrap());
        assert!(store.list_all().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn notify_fields_roundtrip_and_update() {
        let dir = tempdir().unwrap();
        let store = CronStore::open(dir.path()).unwrap();

        // Insert a row with notify fields set
        let mut row = CronTaskRow::new(
            "n1".into(),
            "Notify Task".into(),
            "agnes".into(),
            "0 9 * * *".into(),
            "daily brief".into(),
        );
        row.notify_channel = Some("discord".into());
        row.notify_chat_id = Some("1234567890".into());
        row.notify_thread_id = Some("9876543210".into());
        store.insert(&row).await.unwrap();

        // Round-trip through the DB
        let got = store.get("n1").await.unwrap().unwrap();
        assert!(got.has_notify_target());
        assert_eq!(got.notify_channel.as_deref(), Some("discord"));
        assert_eq!(got.notify_chat_id.as_deref(), Some("1234567890"));
        assert_eq!(got.notify_thread_id.as_deref(), Some("9876543210"));

        // update_fields preserves notify columns
        store
            .update_fields("n1", "Renamed", "agnes", "0 9 * * *", "brief", true)
            .await
            .unwrap();
        let got = store.get("n1").await.unwrap().unwrap();
        assert_eq!(got.name, "Renamed");
        assert_eq!(got.notify_channel.as_deref(), Some("discord"));

        // update_notify can clear a field with None
        store
            .update_notify("n1", Some("telegram"), Some("555"), None)
            .await
            .unwrap();
        let got = store.get("n1").await.unwrap().unwrap();
        assert_eq!(got.notify_channel.as_deref(), Some("telegram"));
        assert_eq!(got.notify_chat_id.as_deref(), Some("555"));
        assert_eq!(got.notify_thread_id, None);

        // has_notify_target is false when channel is empty
        store.update_notify("n1", None, None, None).await.unwrap();
        let got = store.get("n1").await.unwrap().unwrap();
        assert!(!got.has_notify_target());
    }

    #[tokio::test]
    async fn cron_timezone_roundtrip_and_clear() {
        let dir = tempdir().unwrap();
        let store = CronStore::open(dir.path()).unwrap();

        let mut row = CronTaskRow::new(
            "tz1".into(),
            "Timezone Task".into(),
            "agnes".into(),
            "0 9 * * *".into(),
            "daily brief".into(),
        );
        row.cron_timezone = Some("Asia/Taipei".into());
        store.insert(&row).await.unwrap();

        let got = store.get("tz1").await.unwrap().unwrap();
        assert_eq!(got.cron_timezone.as_deref(), Some("Asia/Taipei"));

        // update_fields must preserve cron_timezone
        store
            .update_fields("tz1", "Renamed", "agnes", "0 9 * * *", "brief", true)
            .await
            .unwrap();
        let got = store.get("tz1").await.unwrap().unwrap();
        assert_eq!(got.cron_timezone.as_deref(), Some("Asia/Taipei"));

        // update_cron_timezone can flip to another zone
        store
            .update_cron_timezone("tz1", Some("America/New_York"))
            .await
            .unwrap();
        let got = store.get("tz1").await.unwrap().unwrap();
        assert_eq!(got.cron_timezone.as_deref(), Some("America/New_York"));

        // Passing None clears it (reverts to UTC)
        store.update_cron_timezone("tz1", None).await.unwrap();
        let got = store.get("tz1").await.unwrap().unwrap();
        assert_eq!(got.cron_timezone, None);
    }

    #[tokio::test]
    async fn notify_columns_migration_is_idempotent() {
        // Simulate a pre-v1.8.22 DB by creating it, then re-opening — the
        // ALTER TABLE calls in init_schema must not fail on the second pass
        // when the columns already exist.
        let dir = tempdir().unwrap();
        let store1 = CronStore::open(dir.path()).unwrap();
        drop(store1);
        let store2 = CronStore::open(dir.path()).unwrap();
        // If open succeeded the ALTER idempotency contract holds.
        let _ = store2.list_all().await.unwrap();
    }

    #[tokio::test]
    async fn trigger_fields_default_and_roundtrip() {
        let dir = tempdir().unwrap();
        let store = CronStore::open(dir.path()).unwrap();

        // A freshly-created row defaults to the legacy time trigger.
        let row = CronTaskRow::new(
            "g1".into(),
            "Gated".into(),
            "agnes".into(),
            "*/5 * * * *".into(),
            "run report".into(),
        );
        assert_eq!(row.trigger_kind, "time");
        assert!(row.condition_script.is_none());
        store.insert(&row).await.unwrap();

        // Promote to a condition trigger.
        store
            .update_trigger("g1", "condition", Some("echo '{\"fire\":true}'"), None)
            .await
            .unwrap();
        let got = store.get("g1").await.unwrap().unwrap();
        assert_eq!(got.trigger_kind, "condition");
        assert_eq!(
            got.condition_script.as_deref(),
            Some("echo '{\"fire\":true}'")
        );
        assert!(got.watch_command.is_none());

        // update_fields must preserve the trigger columns (it only touches
        // name/agent/cron/task/enabled).
        store
            .update_fields("g1", "Renamed", "agnes", "*/5 * * * *", "run report", true)
            .await
            .unwrap();
        let got = store.get("g1").await.unwrap().unwrap();
        assert_eq!(got.trigger_kind, "condition");
        assert_eq!(
            got.condition_script.as_deref(),
            Some("echo '{\"fire\":true}'")
        );
    }

    #[tokio::test]
    async fn condition_state_roundtrip_and_size_cap() {
        let dir = tempdir().unwrap();
        let store = CronStore::open(dir.path()).unwrap();
        let row = CronTaskRow::new(
            "s1".into(),
            "Stateful".into(),
            "agnes".into(),
            "* * * * *".into(),
            "poll".into(),
        );
        store.insert(&row).await.unwrap();

        // A small state persists and reads back.
        store
            .update_condition_state("s1", Some(r#"{"cursor":42}"#))
            .await
            .unwrap();
        let got = store.get("s1").await.unwrap().unwrap();
        assert_eq!(got.condition_state.as_deref(), Some(r#"{"cursor":42}"#));

        // Oversize state is rejected fail-closed and never stored.
        let big = "y".repeat(crate::condition_eval::MAX_STATE_BYTES + 1);
        let err = store
            .update_condition_state("s1", Some(&big))
            .await
            .unwrap_err();
        assert!(err.contains("exceeds"), "unexpected error: {err}");
        // Prior value is unchanged.
        let got = store.get("s1").await.unwrap().unwrap();
        assert_eq!(got.condition_state.as_deref(), Some(r#"{"cursor":42}"#));

        // None clears it.
        store.update_condition_state("s1", None).await.unwrap();
        let got = store.get("s1").await.unwrap().unwrap();
        assert_eq!(got.condition_state, None);
    }

    #[tokio::test]
    async fn trigger_columns_migration_is_idempotent() {
        // Re-opening must not fail on the ADD COLUMN calls for the G3 columns.
        let dir = tempdir().unwrap();
        let store1 = CronStore::open(dir.path()).unwrap();
        let row = CronTaskRow::new(
            "m1".into(),
            "M".into(),
            "agnes".into(),
            "* * * * *".into(),
            "x".into(),
        );
        store1.insert(&row).await.unwrap();
        drop(store1);
        let store2 = CronStore::open(dir.path()).unwrap();
        // Legacy-shaped row reads back with the default trigger_kind.
        let got = store2.get("m1").await.unwrap().unwrap();
        assert_eq!(got.trigger_kind, "time");
    }

    #[tokio::test]
    async fn migrate_from_jsonl_archives_file() {
        let dir = tempdir().unwrap();
        let jsonl = dir.path().join("cron_tasks.jsonl");
        tokio::fs::write(
            &jsonl,
            r#"{"id":"a","name":"A","agent_id":"agnes","cron":"0 9 * * *","task":"hello","enabled":true}
{"id":"b","name":"B","agent_id":"agnes","cron":"0 10 * * *","task":"world","enabled":false}
"#,
        )
        .await
        .unwrap();

        let store = CronStore::open(dir.path()).unwrap();
        let migrated = store.migrate_from_jsonl(dir.path()).await.unwrap();
        assert_eq!(migrated, 2);
        assert_eq!(store.list_all().await.unwrap().len(), 2);
        assert!(!jsonl.exists());
        assert!(dir.path().join("cron_tasks.jsonl.migrated").exists());

        // Second run is a no-op (file already archived).
        let again = store.migrate_from_jsonl(dir.path()).await.unwrap();
        assert_eq!(again, 0);
    }
    #[tokio::test]
    async fn fields_and_notification_update_together_and_can_clear() {
        let dir = tempdir().unwrap();
        let store = CronStore::open(dir.path()).unwrap();
        let row = CronTaskRow::new("notify-atomic".into(), "Before".into(), "bot".into(), "0 9 * * *".into(), "before".into());
        store.insert(&row).await.unwrap();
        assert!(store.update_fields_with_notify(&row.id, "After", "bot", "0 10 * * *", "after", true,
            Some("discord"), Some("chat"), Some("thread")).await.unwrap());
        let updated = store.get(&row.id).await.unwrap().unwrap();
        assert_eq!(updated.name, "After");
        assert_eq!(updated.task, "after");
        assert_eq!(updated.notify_channel.as_deref(), Some("discord"));
        assert_eq!(updated.notify_chat_id.as_deref(), Some("chat"));
        assert_eq!(updated.notify_thread_id.as_deref(), Some("thread"));
        store.update_fields_with_notify(&row.id, "Cleared", "bot", "0 10 * * *", "after", true,
            None, None, None).await.unwrap();
        assert!(!store.get(&row.id).await.unwrap().unwrap().has_notify_target());
    }

}

// Shared writer used by ordinary creation and migration transactions.
fn insert_cron_row(conn:&Connection,row:&CronTaskRow)->Result<(),String> {
        conn.execute(
            "INSERT INTO cron_tasks
                (id, name, agent_id, cron, task, enabled,
                 created_at, updated_at, last_run_at, last_status, last_error,
                 run_count, failure_count,
                 notify_channel, notify_chat_id, notify_thread_id,
                 cron_timezone,
                 trigger_kind, condition_script, condition_state, watch_command, on_behalf_of, created_by_user_id, scoped_by_user_id, notify_sender, notify_origin, last_delivery_status, last_delivery_reason, notify_origin_proof)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                     ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29)",
            params![
                row.id,
                row.name,
                row.agent_id,
                row.cron,
                row.task,
                if row.enabled { 1 } else { 0 },
                row.created_at,
                row.updated_at,
                row.last_run_at,
                row.last_status,
                row.last_error,
                row.run_count,
                row.failure_count,
                row.notify_channel,
                row.notify_chat_id,
                row.notify_thread_id,
                row.cron_timezone,
                row.trigger_kind,
                row.condition_script,
                row.condition_state,
                row.watch_command,
                row.on_behalf_of,
                row.created_by_user_id,
                row.scoped_by_user_id,
                row.notify_sender,
                row.notify_origin,
                row.last_delivery_status,
                row.last_delivery_reason,
                // A proof only ever accompanies its origin.
                row.notify_origin.as_ref().and(row.notify_origin_proof.as_ref()),
            ],
        )
        .map_err(|e| format!("insert cron task: {e}"))?;
        Ok(())
}

#[path="cron_store_migration.rs"]
mod migration;

#[cfg(test)]
mod isolation_tests {
    use super::*;
    use std::{future::Future, sync::{Arc, atomic::{AtomicBool, Ordering}}, task::Poll};

    #[tokio::test]
    async fn finite_cron_query_intersects_owner_grants_and_enabled_state() {
        let home = tempfile::tempdir().unwrap();
        let store = CronStore::open(home.path()).unwrap();
        for (id, owner) in [("a", "alice"), ("b", "alice"), ("secret", "bob"), ("new", "alice")] {
            store.insert(&CronTaskRow::new(id.into(), id.into(), owner.into(), "0 * * * * *".into(), id.into())).await.unwrap();
        }
        store.set_enabled("b", false).await.unwrap();
        let ids = vec!["a".into(), "b".into(), "secret".into()];
        let rows = store.list_isolated("alice", &ids, false).await.unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| row.agent_id == "alice" && row.id != "new"));
        assert_eq!(store.list_isolated("alice", &ids, true).await.unwrap()[0].id, "a");
        assert!(store.list_isolated("alice", &[], false).await.unwrap().is_empty());
        store.conn.lock().await.execute("UPDATE cron_tasks SET agent_id='bob' WHERE id='a'", []).unwrap();
        assert!(store.list_isolated("alice", &ids, true).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn revoked_during_sqlite_busy_wait_does_not_publish_cron_update() {
        static SAW_BUSY: AtomicBool = AtomicBool::new(false);
        SAW_BUSY.store(false, Ordering::SeqCst);
        let home = tempfile::tempdir().unwrap();
        let store = CronStore::open(home.path()).unwrap();
        store.insert(&CronTaskRow::new("busy".into(), "busy".into(), "alice".into(),
            "0 * * * * *".into(), "x".into())).await.unwrap();
        store.conn.lock().await.busy_handler(Some(|_| {
            SAW_BUSY.store(true, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(1));
            true
        })).unwrap();
        let live = Arc::new(AtomicBool::new(true));
        let other_live = live.clone();
        let path = home.path().join("cron_tasks.db");
        let (ready, wait_ready) = std::sync::mpsc::channel();
        let holder = std::thread::spawn(move || {
            let mut other = Connection::open(path).unwrap();
            let tx = other.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
            ready.send(()).unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !SAW_BUSY.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            other_live.store(false, Ordering::SeqCst);
            drop(tx);
        });
        wait_ready.recv().unwrap();
        let result = duduclaw_mcp_boundary::io_authority::scope(
            crate::isolation_io_test_support::context(live), store.set_enabled("busy", false)).await;
        holder.join().unwrap();
        assert!(SAW_BUSY.load(Ordering::SeqCst));
        assert!(result.is_err());
        assert!(store.get("busy").await.unwrap().unwrap().enabled);
    }

    #[tokio::test]
    async fn revoked_during_cron_lock_wait_refuses_write_and_collection() {
        let home = tempfile::tempdir().unwrap();
        let store = CronStore::open(home.path()).unwrap();
        let row = CronTaskRow::new("task".into(), "task".into(), "alice".into(), "0 * * * * *".into(), "x".into());
        store.insert(&row).await.unwrap();
        let held = store.conn.lock().await;
        let live = Arc::new(AtomicBool::new(true));
        let request = duduclaw_mcp_boundary::io_authority::scope(
            crate::isolation_io_test_support::context(live.clone()), store.set_enabled("task", false));
        tokio::pin!(request);
        std::future::poll_fn(|cx| { assert!(request.as_mut().poll(cx).is_pending()); Poll::Ready(()) }).await;
        live.store(false, Ordering::SeqCst);
        drop(held);
        assert!(request.await.is_err());
        assert!(store.get("task").await.unwrap().unwrap().enabled);
        duduclaw_mcp_boundary::io_authority::scope(crate::isolation_io_test_support::context(live), async {
            assert!(store.list_isolated("alice", &["task".into()], false).await.is_err());
            assert!(CronStore::open(home.path()).is_err());
        }).await;
    }
}

#[cfg(test)]
mod channel_delivery_tests {
    use super::*;

    #[tokio::test]
    async fn existing_database_gets_origin_sender_and_delivery_columns() {
        let home = tempfile::tempdir().unwrap();
        let conn = Connection::open(home.path().join("cron_tasks.db")).unwrap();
        conn.execute_batch(include_str!("../../duduclaw-import/src/cron-v180.sql")).unwrap();
        conn.execute_batch("INSERT INTO cron_tasks(id,name,agent_id,cron,task,created_at,updated_at)
            VALUES('old','Old','sales','0 9 * * *','report','then','then');").unwrap();
        drop(conn);
        let store = CronStore::open(home.path()).unwrap();
        let old = store.get("old").await.unwrap().unwrap();
        assert!(old.notify_sender.is_none() && old.notify_origin.is_none() && old.last_delivery_status.is_none());
        let mut row = CronTaskRow::new("new".into(), "New".into(), "sales".into(), "0 9 * * *".into(), "report".into());
        row.notify_sender = Some("sales".into());
        row.notify_origin = Some("googlechat:spaces/ORIGIN".into());
        store.insert(&row).await.unwrap();
        store.record_run_with_delivery("new", true, None, Some(DeliveryOutcome::Failed)).await.unwrap();
        drop(store);
        let store = CronStore::open(home.path()).unwrap();
        let row = store.get("new").await.unwrap().unwrap();
        assert_eq!(row.notify_sender.as_deref(), Some("sales"));
        assert_eq!(row.notify_origin.as_deref(), Some("googlechat:spaces/ORIGIN"));
        assert_eq!(row.last_status.as_deref(), Some("success"));
        assert_eq!(row.last_delivery_status.as_deref(), Some("delivery_failed"));
        store.record_run_with_delivery("new", true, None, Some(DeliveryOutcome::Delivered)).await.unwrap();
        let row = store.list_all().await.unwrap().into_iter().find(|r| r.id == "new").unwrap();
        assert_eq!(row.last_delivery_status.as_deref(), Some("delivered"));
        assert!(row.last_delivery_reason.is_none());
        store.record_run_with_delivery("new", true, None, Some(DeliveryOutcome::Refused("origin_access_revoked"))).await.unwrap();
        let row = store.get("new").await.unwrap().unwrap();
        assert_eq!(row.last_delivery_status.as_deref(), Some("delivery_refused"));
        assert_eq!(row.last_delivery_reason.as_deref(), Some("origin_access_revoked"));
        assert!(old.notify_origin_proof.is_none(), "legacy rows carry no origin proof");
    }

    #[tokio::test]
    async fn origin_proof_round_trips_never_serializes_and_drops_with_owner_change() {
        let home = tempfile::tempdir().unwrap();
        let store = CronStore::open(home.path()).unwrap();
        let mut row = CronTaskRow::new("p".into(), "P".into(), "sales".into(), "0 9 * * *".into(), "report".into());
        row.notify_origin = Some("googlechat:spaces/ORIGIN".into());
        row.notify_origin_proof = Some("{\"v\":1}".into());
        store.insert(&row).await.unwrap();
        let mut orphan = CronTaskRow::new("q".into(), "Q".into(), "sales".into(), "0 9 * * *".into(), "report".into());
        orphan.notify_origin_proof = Some("{\"v\":1}".into());
        store.insert(&orphan).await.unwrap();
        assert!(store.get("q").await.unwrap().unwrap().notify_origin_proof.is_none(), "no proof without an origin");
        let got = store.get("p").await.unwrap().unwrap();
        assert_eq!(got.notify_origin_proof.as_deref(), Some("{\"v\":1}"));
        assert!(serde_json::to_value(&got).unwrap().get("notify_origin_proof").is_none());
        store.update_fields("p", "P", "hr", "0 9 * * *", "report", true).await.unwrap();
        let moved = store.get("p").await.unwrap().unwrap();
        assert!(moved.notify_origin.is_none() && moved.notify_origin_proof.is_none());
    }
}
