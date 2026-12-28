//! Persistent SQLite execution queue (`cron_run_queue`) and startup recovery
//! for RM-256.
//!
//! Lives in `<home>/cron_tasks.db` alongside `cron_tasks`. Because
//! `cron_tasks.db` does not enable `PRAGMA foreign_keys = ON`, schema DDL never
//! relies on `ON DELETE CASCADE`; task deletion and pause paths explicitly
//! cancel pending `queued` rows in the same `BEGIN IMMEDIATE` transaction.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::path::Path;
use std::sync::Mutex as StdMutex;
use std::time::Duration as StdDuration;

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use tracing::warn;

use super::{CronStore, verify_io};

/// Error code recorded on runs interrupted across a gateway restart.
pub const ERROR_INTERRUPTED_BY_RESTART: &str = "interrupted_by_restart";
/// Delivery/error marker recorded when a routed occurrence was left in
/// `attempting` across a restart (in-memory ticket lost, external delivery
/// outcome unknown).
pub const DELIVERY_UNCERTAIN_ON_RESTART: &str = "delivery_uncertain_on_restart";
/// Error code recorded when a queued run passes `queue_deadline_at`.
pub const ERROR_QUEUE_TIMED_OUT: &str = "cron_queue_timed_out";
/// Error code recorded on `cron_tasks` when `max_queue_depth` rejects enqueue.
pub const ERROR_CRON_QUEUE_FULL: &str = "cron_queue_full";

/// Default priority assigned to scheduled runs.
pub const PRIORITY_SCHEDULED: i64 = 0;
/// Elevated priority assigned to `owner_ask_resume` runs.
pub const PRIORITY_OWNER_ASK_RESUME: i64 = 5;

/// Exponential backoff delays (ms) for `SQLITE_BUSY` completion writeback retries.
pub const SETTLEMENT_RETRY_DELAYS_MS: [u64; 5] = [100, 200, 400, 800, 1600];

/// Upper bound on buffered in-memory pending settlements if SQLite stays locked.
const MAX_PENDING_SETTLEMENTS: usize = 4096;

const QUEUE_SELECT_COLS: &str = "id, task_id, trigger_source, scheduled_slot_unix, dedupe_key, \
    priority, status, substatus, enqueued_at, queue_deadline_at, first_deferred_at, \
    started_at, finished_at, worker_instance_id, owner_user_id, error, \
    notified_timeout, delivery_slot_json, updated_at";

/// Trigger origin for a persisted queue entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueTriggerSource {
    Scheduled,
    OwnerAskResume,
}

impl QueueTriggerSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Scheduled => "scheduled",
            Self::OwnerAskResume => "owner_ask_resume",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "scheduled" => Some(Self::Scheduled),
            "owner_ask_resume" => Some(Self::OwnerAskResume),
            _ => None,
        }
    }

    pub fn default_priority(self) -> i64 {
        match self {
            Self::Scheduled => PRIORITY_SCHEDULED,
            Self::OwnerAskResume => PRIORITY_OWNER_ASK_RESUME,
        }
    }
}

/// Lifecycle state stored in `cron_run_queue.status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueRunStatus {
    Queued,
    Running,
    Completed,
    Failed,
    QueueTimedOut,
    Cancelled,
}

impl QueueRunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::QueueTimedOut => "queue_timed_out",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "queued" => Some(Self::Queued),
            "running" => Some(Self::Running),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "queue_timed_out" => Some(Self::QueueTimedOut),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::QueueTimedOut | Self::Cancelled
        )
    }
}

/// Fine-grained outcome qualifier stored in `cron_run_queue.substatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueRunSubstatus {
    Ok,
    SkippedCondition,
    SkippedAutonomy,
    AwaitingReply,
    CompletedViaReceiptRecovery,
    DeliveryUncertain,
    InterruptedByRestart,
}

impl QueueRunSubstatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::SkippedCondition => "skipped_condition",
            Self::SkippedAutonomy => "skipped_autonomy",
            Self::AwaitingReply => "awaiting_reply",
            Self::CompletedViaReceiptRecovery => "completed_via_receipt_recovery",
            Self::DeliveryUncertain => "delivery_uncertain",
            Self::InterruptedByRestart => "interrupted_by_restart",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "ok" => Some(Self::Ok),
            "skipped_condition" => Some(Self::SkippedCondition),
            "skipped_autonomy" => Some(Self::SkippedAutonomy),
            "awaiting_reply" => Some(Self::AwaitingReply),
            "completed_via_receipt_recovery" => Some(Self::CompletedViaReceiptRecovery),
            "delivery_uncertain" => Some(Self::DeliveryUncertain),
            "interrupted_by_restart" => Some(Self::InterruptedByRestart),
            _ => None,
        }
    }
}

/// One persisted row in `cron_run_queue`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedRunRow {
    pub id: String,
    pub task_id: String,
    pub trigger_source: QueueTriggerSource,
    pub scheduled_slot_unix: Option<i64>,
    pub dedupe_key: String,
    pub priority: i64,
    pub status: QueueRunStatus,
    pub substatus: Option<QueueRunSubstatus>,
    pub enqueued_at: i64,
    pub queue_deadline_at: i64,
    pub first_deferred_at: Option<i64>,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    pub worker_instance_id: Option<String>,
    pub owner_user_id: Option<String>,
    pub error: Option<String>,
    pub notified_timeout: bool,
    pub delivery_slot_json: Option<String>,
    pub updated_at: i64,
}

/// Parameters for enqueuing a cron execution into `cron_run_queue`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnqueueRequest {
    pub task_id: String,
    pub trigger_source: QueueTriggerSource,
    pub scheduled_slot_unix: Option<i64>,
    pub dedupe_key: String,
    pub priority: Option<i64>,
    pub owner_user_id: Option<String>,
    pub delivery_slot_json: Option<String>,
}

impl EnqueueRequest {
    /// Build a deterministic `dedupe_key` for a scheduled slot:
    /// `"sched:<task_id>:<slot_unix>"`.
    pub fn scheduled_dedupe_key(task_id: &str, slot_unix: i64) -> String {
        format!("sched:{task_id}:{slot_unix}")
    }

    /// Build a deterministic `dedupe_key` for an `owner_ask_resume` run:
    /// `"resume:<task_id>:<run_id>"`.
    pub fn resume_dedupe_key(task_id: &str, run_id: &str) -> String {
        format!("resume:{task_id}:{run_id}")
    }

    /// Construct a standard scheduled enqueue request.
    pub fn scheduled(
        task_id: impl Into<String>,
        slot_unix: i64,
        owner_user_id: Option<String>,
        delivery_slot_json: Option<String>,
    ) -> Self {
        let task_id = task_id.into();
        let dedupe_key = Self::scheduled_dedupe_key(&task_id, slot_unix);
        Self {
            task_id,
            trigger_source: QueueTriggerSource::Scheduled,
            scheduled_slot_unix: Some(slot_unix),
            dedupe_key,
            priority: None,
            owner_user_id,
            delivery_slot_json,
        }
    }

    /// Construct a standard `owner_ask_resume` enqueue request.
    pub fn owner_ask_resume(
        task_id: impl Into<String>,
        resume_run_id: &str,
        owner_user_id: Option<String>,
    ) -> Self {
        let task_id = task_id.into();
        let dedupe_key = Self::resume_dedupe_key(&task_id, resume_run_id);
        Self {
            task_id,
            trigger_source: QueueTriggerSource::OwnerAskResume,
            scheduled_slot_unix: None,
            dedupe_key,
            priority: None,
            owner_user_id,
            delivery_slot_json: None,
        }
    }
}

/// Result of calling [`CronStore::enqueue_run`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnqueueOutcome {
    Enqueued(QueuedRunRow),
    Duplicate,
    QueueFull {
        current_depth: usize,
        max_depth: usize,
    },
}

/// Writeback for a running queue row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueSettlement {
    Finished {
        run_id: String,
        status: QueueRunStatus,
        substatus: Option<QueueRunSubstatus>,
        finished_at: i64,
        error: Option<String>,
    },
    /// The owner-ask attempt was never claimed. Release its dedupe key.
    ReleaseUnclaimedResume { run_id: String },
}

impl QueueSettlement {
    pub(crate) fn run_id(&self) -> &str {
        match self {
            Self::Finished { run_id, .. } | Self::ReleaseUnclaimedResume { run_id } => run_id,
        }
    }
}

/// Outcome of [`CronStore::complete_run_with_retry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettlementOutcome {
    /// Persisted to SQLite (`true` if the row transitioned from `running`).
    Settled(bool),
    /// Exhausted `SQLITE_BUSY` retries and buffered into [`PendingSettlements`].
    DeferredToPending,
}

/// Summary of draining [`PendingSettlements`] into [`CronStore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SettlementFlushReport {
    pub flushed: usize,
    pub remaining: usize,
    pub dropped: usize,
}

/// Bounded in-memory fallback buffer for completion settlements that exhausted
/// `SQLITE_BUSY` retries. Drained by the dispatcher at the start of every cycle.
#[derive(Debug, Default)]
pub struct PendingSettlements {
    items: StdMutex<VecDeque<QueueSettlement>>,
}

impl PendingSettlements {
    pub fn new() -> Self {
        Self {
            items: StdMutex::new(VecDeque::new()),
        }
    }

    /// Buffer a settlement for later replay. Replaces any older entry with the
    /// same `run_id` and evicts the oldest entry if the safety cap is exceeded.
    pub fn push(&self, settlement: QueueSettlement) {
        let mut guard = self.items.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = guard.iter().position(|item| item.run_id() == settlement.run_id()) {
            guard[pos] = settlement;
            return;
        }
        if guard.len() >= MAX_PENDING_SETTLEMENTS {
            if let Some(evicted) = guard.pop_front() {
                warn!(
                    run_id = %evicted.run_id(),
                    cap = MAX_PENDING_SETTLEMENTS,
                    "pending cron settlement buffer full; evicting oldest entry"
                );
            }
        }
        guard.push_back(settlement);
    }

    pub fn len(&self) -> usize {
        self.items.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Attempt to write every buffered settlement back into `store`. Any entry
    /// still hitting `SQLITE_BUSY` is preserved in FIFO order for the next pass;
    /// non-busy permanent errors are logged and dropped so they cannot wedge
    /// subsequent settlements.
    pub async fn drain_into_store(&self, store: &CronStore) -> SettlementFlushReport {
        let batch: Vec<QueueSettlement> = {
            let mut guard = self.items.lock().unwrap_or_else(|e| e.into_inner());
            guard.drain(..).collect()
        };
        if batch.is_empty() {
            return SettlementFlushReport::default();
        }

        let mut report = SettlementFlushReport::default();
        let mut retry_later = Vec::new();
        for settlement in batch {
            match store.complete_run(&settlement).await {
                Ok(_) => {
                    report.flushed += 1;
                }
                Err(err) if err.is_busy() => {
                    warn!(
                        run_id = %settlement.run_id(),
                        error = %err,
                        "cron settlement backfill hit SQLITE_BUSY; keeping buffered"
                    );
                    retry_later.push(settlement);
                }
                Err(err) => {
                    warn!(
                        run_id = %settlement.run_id(),
                        error = %err,
                        "dropping permanently failing cron settlement backfill"
                    );
                    report.dropped += 1;
                }
            }
        }

        if !retry_later.is_empty() {
            let mut guard = self.items.lock().unwrap_or_else(|e| e.into_inner());
            for item in retry_later.into_iter().rev() {
                if guard.len() < MAX_PENDING_SETTLEMENTS
                    && !guard.iter().any(|existing| existing.run_id() == item.run_id())
                {
                    guard.push_front(item);
                }
            }
            report.remaining = guard.len();
        } else {
            report.remaining = self.len();
        }
        report
    }
}

/// Structured error returned by queue store operations, preserving `SQLITE_BUSY`
/// classification so callers can release concurrency slots before backing off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueStoreError {
    Busy(String),
    Authority(String),
    InvalidState(String),
    Storage(String),
}

impl QueueStoreError {
    pub fn is_busy(&self) -> bool {
        matches!(self, Self::Busy(_))
    }
}

impl fmt::Display for QueueStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy(msg)
            | Self::Authority(msg)
            | Self::InvalidState(msg)
            | Self::Storage(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for QueueStoreError {}

impl From<QueueStoreError> for String {
    fn from(err: QueueStoreError) -> Self {
        err.to_string()
    }
}

/// Summary returned by [`CronStore::recover_on_startup`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StartupRecoveryReport {
    pub recovered_queued: Vec<QueuedRunRow>,
    pub cancelled_stale_queued: usize,
    pub timed_out_queued: Vec<QueuedRunRow>,
    pub interrupted_running: Vec<QueuedRunRow>,
    pub recovered_via_receipt: Vec<QueuedRunRow>,
    pub delivery_uncertain: Vec<QueuedRunRow>,
}

/// Per-task active queue snapshot used by `cron.list` and `cron.queue_status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskQueueSnapshot {
    pub run_id: String,
    pub status: QueueRunStatus,
    pub enqueued_at: i64,
    pub started_at: Option<i64>,
    pub first_deferred_at: Option<i64>,
    pub queue_position: Option<usize>,
    pub deferred_secs: Option<i64>,
}

/// Global queue summary used by observability RPCs and dashboard status badges.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct QueueSummary {
    pub queued_count: usize,
    pub running_count: usize,
    pub deferred_count: usize,
    pub oldest_queued_at: Option<i64>,
    pub per_task: BTreeMap<String, TaskQueueSnapshot>,
}

/// Idempotent schema initialization for `cron_run_queue`.
pub(super) fn init_schema(conn: &Connection) -> Result<(), String> {
    verify_io()?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS cron_run_queue (
             id                  TEXT PRIMARY KEY,
             task_id             TEXT NOT NULL,
             trigger_source      TEXT NOT NULL CHECK (trigger_source IN ('scheduled', 'owner_ask_resume')),
             scheduled_slot_unix INTEGER,
             dedupe_key          TEXT NOT NULL UNIQUE,
             priority            INTEGER NOT NULL DEFAULT 0,
             status              TEXT NOT NULL CHECK (status IN (
                                     'queued', 'running', 'completed', 'failed',
                                     'queue_timed_out', 'cancelled'
                                 )),
             substatus           TEXT,
             enqueued_at         INTEGER NOT NULL,
             queue_deadline_at   INTEGER NOT NULL,
             first_deferred_at   INTEGER,
             started_at          INTEGER,
             finished_at         INTEGER,
             worker_instance_id  TEXT,
             owner_user_id       TEXT,
             error               TEXT,
             notified_timeout    INTEGER NOT NULL DEFAULT 0 CHECK (notified_timeout IN (0, 1)),
             delivery_slot_json  TEXT,
             updated_at          INTEGER NOT NULL
         );

         CREATE INDEX IF NOT EXISTS idx_cron_queue_dispatch
             ON cron_run_queue(status, priority DESC, enqueued_at ASC)
             WHERE status = 'queued';

         CREATE INDEX IF NOT EXISTS idx_cron_queue_task_active
             ON cron_run_queue(task_id, status)
             WHERE status IN ('queued', 'running');

         CREATE INDEX IF NOT EXISTS idx_cron_queue_recovery
             ON cron_run_queue(status, queue_deadline_at)
             WHERE status IN ('queued', 'running');

         CREATE INDEX IF NOT EXISTS idx_cron_queue_finished
             ON cron_run_queue(finished_at)
             WHERE finished_at IS NOT NULL;",
    )
    .map_err(|e| format!("init cron_run_queue schema: {e}"))?;
    Ok(())
}

/// Cancel only `queued` rows for `task_id` inside an existing write transaction.
/// Never touches `running` or terminal rows.
pub(super) fn cancel_queued_for_task_in_tx(
    conn: &Connection,
    task_id: &str,
    now_unix: i64,
    reason: &str,
) -> Result<usize, String> {
    let changed = conn
        .execute(
            "UPDATE cron_run_queue
             SET status = 'cancelled',
                 finished_at = ?2,
                 error = ?3,
                 updated_at = ?2
             WHERE task_id = ?1 AND status = 'queued'",
            params![task_id, now_unix, reason],
        )
        .map_err(|e| format!("cancel queued runs for task: {e}"))?;
    Ok(changed)
}

impl CronStore {
    /// Persist a new run in `cron_run_queue` with `dedupe_key` idempotency,
    /// per-task duplicate-queued suppression, and global `max_queue_depth`
    /// enforcement.
    pub async fn enqueue_run(
        &self,
        req: EnqueueRequest,
        now_unix: i64,
        max_queue_wait_secs: u64,
        max_queue_depth: usize,
    ) -> Result<EnqueueOutcome, QueueStoreError> {
        if req.task_id.is_empty() || req.dedupe_key.is_empty() {
            return Err(QueueStoreError::InvalidState(
                "task_id and dedupe_key must be non-empty".into(),
            ));
        }
        if req.trigger_source == QueueTriggerSource::Scheduled && req.scheduled_slot_unix.is_none()
        {
            return Err(QueueStoreError::InvalidState(
                "scheduled queue entry requires scheduled_slot_unix".into(),
            ));
        }

        let mut guard = self.conn.lock().await;
        let tx = begin_write_queue(&mut guard)?;

        let dup_key: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM cron_run_queue WHERE dedupe_key = ?1)",
                params![&req.dedupe_key],
                |r| r.get(0),
            )
            .map_err(|e| map_rusqlite_err("check dedupe_key", e))?;
        if dup_key {
            return Ok(EnqueueOutcome::Duplicate);
        }

        if req.trigger_source == QueueTriggerSource::Scheduled {
            let already_queued: bool = tx
                .query_row(
                    "SELECT EXISTS(
                         SELECT 1 FROM cron_run_queue
                         WHERE task_id = ?1 AND trigger_source = 'scheduled' AND status = 'queued'
                     )",
                    params![&req.task_id],
                    |r| r.get(0),
                )
                .map_err(|e| map_rusqlite_err("check duplicate queued task", e))?;
            if already_queued {
                return Ok(EnqueueOutcome::Duplicate);
            }
        }

        let queued_depth: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM cron_run_queue WHERE status = 'queued'",
                [],
                |r| r.get(0),
            )
            .map_err(|e| map_rusqlite_err("count queued depth", e))?;
        let current_depth = usize::try_from(queued_depth.max(0)).unwrap_or(usize::MAX);
        if current_depth >= max_queue_depth {
            let now_rfc3339 = unix_to_rfc3339(now_unix);
            tx.execute(
                "UPDATE cron_tasks
                 SET last_status = 'skipped',
                     last_error = ?2,
                     updated_at = ?3
                 WHERE id = ?1",
                params![&req.task_id, ERROR_CRON_QUEUE_FULL, now_rfc3339],
            )
            .map_err(|e| map_rusqlite_err("record queue full skip", e))?;
            commit_write_queue(tx)?;
            return Ok(EnqueueOutcome::QueueFull {
                current_depth,
                max_depth: max_queue_depth,
            });
        }

        let id = uuid::Uuid::new_v4().to_string();
        let priority = req
            .priority
            .unwrap_or_else(|| req.trigger_source.default_priority());
        let wait_secs = i64::try_from(max_queue_wait_secs).unwrap_or(i64::MAX);
        let queue_deadline_at = now_unix.saturating_add(wait_secs);

        let inserted = tx.execute(
            "INSERT INTO cron_run_queue (
                 id, task_id, trigger_source, scheduled_slot_unix, dedupe_key,
                 priority, status, substatus, enqueued_at, queue_deadline_at,
                 first_deferred_at, started_at, finished_at, worker_instance_id,
                 owner_user_id, error, notified_timeout, delivery_slot_json, updated_at
             ) VALUES (
                 ?1, ?2, ?3, ?4, ?5,
                 ?6, 'queued', NULL, ?7, ?8,
                 NULL, NULL, NULL, NULL,
                 ?9, NULL, 0, ?10, ?7
             )",
            params![
                &id,
                &req.task_id,
                req.trigger_source.as_str(),
                req.scheduled_slot_unix,
                &req.dedupe_key,
                priority,
                now_unix,
                queue_deadline_at,
                &req.owner_user_id,
                &req.delivery_slot_json,
            ],
        );
        match inserted {
            Ok(_) => {}
            Err(err)
                if err.sqlite_error_code() == Some(rusqlite::ErrorCode::ConstraintViolation) =>
            {
                return Ok(EnqueueOutcome::Duplicate);
            }
            Err(err) => return Err(map_rusqlite_err("insert cron_run_queue", err)),
        }

        let row = QueuedRunRow {
            id,
            task_id: req.task_id,
            trigger_source: req.trigger_source,
            scheduled_slot_unix: req.scheduled_slot_unix,
            dedupe_key: req.dedupe_key,
            priority,
            status: QueueRunStatus::Queued,
            substatus: None,
            enqueued_at: now_unix,
            queue_deadline_at,
            first_deferred_at: None,
            started_at: None,
            finished_at: None,
            worker_instance_id: None,
            owner_user_id: req.owner_user_id,
            error: None,
            notified_timeout: false,
            delivery_slot_json: req.delivery_slot_json,
            updated_at: now_unix,
        };
        commit_write_queue(tx)?;
        Ok(EnqueueOutcome::Enqueued(row))
    }

    /// Atomically claim the next eligible `queued` run via CAS (`queued` ->
    /// `running`), recording `started_at` and `worker_instance_id`.
    ///
    /// When `starvation_deferred_before_unix` is `Some(cutoff)`, only rows that
    /// were first deferred at or before `cutoff` are eligible (anti-starvation
    /// override during sustained interactive activity).
    pub async fn claim_next_run(
        &self,
        worker_instance_id: &str,
        now_unix: i64,
        starvation_deferred_before_unix: Option<i64>,
    ) -> Result<Option<QueuedRunRow>, QueueStoreError> {
        if worker_instance_id.is_empty() {
            return Err(QueueStoreError::InvalidState(
                "worker_instance_id must be non-empty".into(),
            ));
        }

        let mut guard = self.conn.lock().await;
        let tx = begin_write_queue(&mut guard)?;

        let candidate_id: Option<String> = match starvation_deferred_before_unix {
            Some(cutoff) => tx
                .query_row(
                    "SELECT id FROM cron_run_queue
                     WHERE status = 'queued'
                       AND queue_deadline_at > ?1
                       AND first_deferred_at IS NOT NULL
                       AND first_deferred_at <= ?2
                     ORDER BY first_deferred_at ASC, priority DESC, enqueued_at ASC, id ASC
                     LIMIT 1",
                    params![now_unix, cutoff],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| map_rusqlite_err("select starvation candidate", e))?,
            None => tx
                .query_row(
                    "SELECT id FROM cron_run_queue
                     WHERE status = 'queued'
                       AND queue_deadline_at > ?1
                     ORDER BY priority DESC, enqueued_at ASC, id ASC
                     LIMIT 1",
                    params![now_unix],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| map_rusqlite_err("select next queued run", e))?,
        };

        let Some(run_id) = candidate_id else {
            return Ok(None);
        };

        let changed = tx
            .execute(
                "UPDATE cron_run_queue
                 SET status = 'running',
                     started_at = ?2,
                     worker_instance_id = ?3,
                     updated_at = ?2
                 WHERE id = ?1 AND status = 'queued'",
                params![&run_id, now_unix, worker_instance_id],
            )
            .map_err(|e| map_rusqlite_err("cas claim queued run", e))?;
        if changed == 0 {
            return Ok(None);
        }

        let row = read_queued_run_in_tx(&tx, &run_id)?;
        commit_write_queue(tx)?;
        Ok(row)
    }

    /// Stamp `first_deferred_at` ONCE on `queued` rows that do not yet have it
    /// set. Existing `first_deferred_at` values are never overwritten, preventing
    /// starvation reset. Returns 0 without opening a write transaction when no
    /// unstamped `queued` rows exist (zero write amplification).
    pub async fn mark_first_deferred_once(&self, now_unix: i64) -> Result<usize, QueueStoreError> {
        let mut guard = self.conn.lock().await;
        verify_io_queue()?;
        let has_unstamped: bool = guard
            .query_row(
                "SELECT EXISTS(
                     SELECT 1 FROM cron_run_queue
                     WHERE status = 'queued' AND first_deferred_at IS NULL
                 )",
                [],
                |r| r.get(0),
            )
            .map_err(|e| map_rusqlite_err("check unstamped deferred runs", e))?;
        if !has_unstamped {
            return Ok(0);
        }

        let tx = begin_write_queue(&mut guard)?;
        let changed = tx
            .execute(
                "UPDATE cron_run_queue
                 SET first_deferred_at = ?1,
                     updated_at = ?1
                 WHERE status = 'queued' AND first_deferred_at IS NULL",
                params![now_unix],
            )
            .map_err(|e| map_rusqlite_err("stamp first_deferred_at", e))?;
        commit_write_queue(tx)?;
        Ok(changed)
    }

    /// Transition all `queued` runs with `queue_deadline_at <= now_unix` to
    /// `queue_timed_out` with `notified_timeout = 1`, returning the expired rows
    /// for one-shot owner/admin notification.
    pub async fn expire_timed_out_runs(
        &self,
        now_unix: i64,
    ) -> Result<Vec<QueuedRunRow>, QueueStoreError> {
        let mut guard = self.conn.lock().await;
        verify_io_queue()?;
        let has_expired: bool = guard
            .query_row(
                "SELECT EXISTS(
                     SELECT 1 FROM cron_run_queue
                     WHERE status = 'queued' AND queue_deadline_at <= ?1
                 )",
                params![now_unix],
                |r| r.get(0),
            )
            .map_err(|e| map_rusqlite_err("check expired queued runs", e))?;
        if !has_expired {
            return Ok(Vec::new());
        }

        let tx = begin_write_queue(&mut guard)?;
        let expired_ids: Vec<String> = {
            let mut stmt = tx
                .prepare(
                    "SELECT id FROM cron_run_queue
                     WHERE status = 'queued' AND queue_deadline_at <= ?1
                     ORDER BY enqueued_at ASC, id ASC",
                )
                .map_err(|e| map_rusqlite_err("prepare expired queued ids", e))?;
            let rows = stmt
                .query_map(params![now_unix], |r| r.get::<_, String>(0))
                .map_err(|e| map_rusqlite_err("query expired queued ids", e))?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(|e| map_rusqlite_err("collect expired queued ids", e))?;
            rows
        };

        let mut expired = Vec::with_capacity(expired_ids.len());
        for run_id in expired_ids {
            let changed = tx
                .execute(
                    "UPDATE cron_run_queue
                     SET status = 'queue_timed_out',
                         finished_at = ?2,
                         error = ?3,
                         notified_timeout = 1,
                         updated_at = ?2
                     WHERE id = ?1 AND status = 'queued'",
                    params![&run_id, now_unix, ERROR_QUEUE_TIMED_OUT],
                )
                .map_err(|e| map_rusqlite_err("expire queued run", e))?;
            if changed > 0 {
                if let Some(row) = read_queued_run_in_tx(&tx, &run_id)? {
                    expired.push(row);
                }
            }
        }
        commit_write_queue(tx)?;
        Ok(expired)
    }

    /// Apply a completion or release an unclaimed owner-ask resume.
    pub async fn complete_run(
        &self,
        settlement: &QueueSettlement,
    ) -> Result<bool, QueueStoreError> {
        let mut guard = self.conn.lock().await;
        let tx = begin_write_queue(&mut guard)?;
        let changed = match settlement {
            QueueSettlement::Finished { run_id, status, substatus, finished_at, error } => {
                if !matches!(status, QueueRunStatus::Completed | QueueRunStatus::Failed) {
                    return Err(QueueStoreError::InvalidState(format!(
                        "complete_run requires completed or failed status, got {}",
                        status.as_str()
                    )));
                }
                tx.execute(
                    "UPDATE cron_run_queue
                     SET status = ?2,
                         substatus = ?3,
                         finished_at = ?4,
                         error = ?5,
                         updated_at = ?4
                     WHERE id = ?1 AND status = 'running'",
                    params![run_id, status.as_str(), substatus.map(QueueRunSubstatus::as_str), finished_at, error],
                )
            }
            QueueSettlement::ReleaseUnclaimedResume { run_id } => tx.execute(
                "DELETE FROM cron_run_queue
                 WHERE id = ?1 AND status = 'running' AND trigger_source = 'owner_ask_resume'",
                [run_id],
            ),
        }
        .map_err(|e| map_rusqlite_err("settle queued run", e))?;
        commit_write_queue(tx)?;
        Ok(changed > 0)
    }

    /// Settle a `running` queue row with the 5-attempt exponential backoff
    /// schedule (`100ms -> 200ms -> 400ms -> 800ms -> 1600ms`) on `SQLITE_BUSY`.
    /// If all retries fail with `SQLITE_BUSY` and `pending` is provided, buffers
    /// the settlement into [`PendingSettlements`] for dispatcher backfill.
    pub async fn complete_run_with_retry(
        &self,
        settlement: QueueSettlement,
        pending: Option<&PendingSettlements>,
    ) -> Result<SettlementOutcome, QueueStoreError> {
        self.complete_run_with_retry_delays(settlement, &SETTLEMENT_RETRY_DELAYS_MS, pending)
            .await
    }

    /// Configurable-delay variant of [`Self::complete_run_with_retry`] for
    /// deterministic unit tests.
    pub async fn complete_run_with_retry_delays(
        &self,
        settlement: QueueSettlement,
        delays_ms: &[u64],
        pending: Option<&PendingSettlements>,
    ) -> Result<SettlementOutcome, QueueStoreError> {
        match self.complete_run(&settlement).await {
            Ok(changed) => return Ok(SettlementOutcome::Settled(changed)),
            Err(err) if err.is_busy() => {
                let mut last_err = err;
                for (attempt, delay_ms) in delays_ms.iter().enumerate() {
                    warn!(
                        run_id = %settlement.run_id(),
                        attempt = attempt + 1,
                        delay_ms = *delay_ms,
                        error = %last_err,
                        "cron settlement hit SQLITE_BUSY; backing off"
                    );
                    tokio::time::sleep(StdDuration::from_millis(*delay_ms)).await;
                    match self.complete_run(&settlement).await {
                        Ok(changed) => return Ok(SettlementOutcome::Settled(changed)),
                        Err(next_err) if next_err.is_busy() => {
                            last_err = next_err;
                        }
                        Err(fatal_err) => return Err(fatal_err),
                    }
                }
                if let Some(buf) = pending {
                    warn!(
                        run_id = %settlement.run_id(),
                        error = %last_err,
                        "cron settlement exhausted SQLITE_BUSY retries; buffering in pending_settlements"
                    );
                    buf.push(settlement);
                    return Ok(SettlementOutcome::DeferredToPending);
                }
                Err(last_err)
            }
            Err(err) => Err(err),
        }
    }

    /// Cancel a single `queued` run by ID. Never cancels `running` or terminal
    /// rows.
    pub async fn cancel_queued_run(
        &self,
        run_id: &str,
        now_unix: i64,
        reason: Option<&str>,
    ) -> Result<bool, QueueStoreError> {
        let mut guard = self.conn.lock().await;
        let tx = begin_write_queue(&mut guard)?;
        let changed = tx
            .execute(
                "UPDATE cron_run_queue
                 SET status = 'cancelled',
                     finished_at = ?2,
                     error = ?3,
                     updated_at = ?2
                 WHERE id = ?1 AND status = 'queued'",
                params![run_id, now_unix, reason.unwrap_or("cancelled")],
            )
            .map_err(|e| map_rusqlite_err("cancel queued run", e))?;
        commit_write_queue(tx)?;
        Ok(changed > 0)
    }

    /// Startup / lock-acquisition recovery for `cron_run_queue`.
    ///
    /// - Reconciles orphaned `running` rows (and any routed `queued` rows that
    ///   already produced an occurrence row) against
    ///   `<home>/sessions.db::routed_cron_occurrences_v1` to avoid colliding
    ///   with `routed::recover`:
    ///   - `ready` / `sent` -> `completed` (`completed_via_receipt_recovery`),
    ///     without bumping `failure_count`.
    ///   - `attempting` -> `completed` (`delivery_uncertain`), without bumping
    ///     `failure_count`, while surfacing `delivery_uncertain_on_restart` on
    ///     `cron_tasks` for dashboard visibility.
    ///   - Non-routed, missing receipt, `running`/`uncertain`/`review`, or
    ///     unreadable `sessions.db` -> `failed` (`interrupted_by_restart`),
    ///     bumping `failure_count` and keeping `dedupe_key` occupied so the
    ///     producer never auto-replays the interrupted slot.
    ///   - Advances `cron_tasks.last_run_at` monotonically on settled `running`
    ///     rows so later pruning cannot re-trigger old crash slots on low-cadence
    ///     legacy schedules (`catch_up_horizon = None`).
    /// - Cancels `queued` rows whose task was deleted or disabled.
    /// - Marks expired `queued` rows (`queue_deadline_at <= now_unix`) as
    ///   `queue_timed_out` with `notified_timeout = 1`.
    /// - Retains still-valid `queued` rows with their original `enqueued_at`
    ///   and `queue_deadline_at`, resetting `first_deferred_at = NULL`.
    pub async fn recover_on_startup(
        &self,
        now_unix: i64,
        worker_instance_id: &str,
    ) -> Result<StartupRecoveryReport, QueueStoreError> {
        if worker_instance_id.is_empty() {
            return Err(QueueStoreError::InvalidState(
                "worker_instance_id must be non-empty".into(),
            ));
        }

        let home_dir = self.db_path.parent().map(Path::to_path_buf);
        let mut guard = self.conn.lock().await;
        verify_io_queue()?;

        let (orphaned_running, pending_queued, routed_task_ids) =
            load_recovery_candidates(&guard, worker_instance_id)?;

        // Perform read-only lookups against `sessions.db` BEFORE opening the
        // `BEGIN IMMEDIATE` write transaction on `cron_tasks.db`.
        let mut routed_lookups: BTreeMap<String, RoutedReceiptLookup> = BTreeMap::new();
        for row in orphaned_running.iter().chain(pending_queued.iter()) {
            if routed_task_ids.contains(&row.task_id) {
                if let Some(slot_unix) = row.scheduled_slot_unix {
                    let lookup =
                        lookup_routed_occurrence_state(home_dir.as_deref(), &row.task_id, slot_unix);
                    routed_lookups.insert(row.id.clone(), lookup);
                }
            }
        }

        let tx = begin_write_queue(&mut guard)?;
        let now_rfc3339 = unix_to_rfc3339(now_unix);
        let mut report = StartupRecoveryReport::default();

        for row in orphaned_running {
            let is_routed = routed_task_ids.contains(&row.task_id);
            let resolution = if is_routed {
                match routed_lookups.get(&row.id) {
                    Some(RoutedReceiptLookup::Found(state)) => match state.as_str() {
                        "ready" | "sent" => OrphanResolution::ReceiptRecovered,
                        "attempting" => OrphanResolution::DeliveryUncertain,
                        _ => OrphanResolution::Interrupted,
                    },
                    _ => OrphanResolution::Interrupted,
                }
            } else {
                OrphanResolution::Interrupted
            };

            apply_orphan_resolution(&tx, &row, resolution, now_unix, &now_rfc3339, &mut report)?;
        }

        for row in pending_queued {
            let task_enabled: Option<bool> = tx
                .query_row(
                    "SELECT enabled != 0 FROM cron_tasks WHERE id = ?1",
                    params![&row.task_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| map_rusqlite_err("check task enabled on recovery", e))?;

            if task_enabled != Some(true) {
                let changed = tx
                    .execute(
                        "UPDATE cron_run_queue
                         SET status = 'cancelled',
                             finished_at = ?2,
                             error = 'task_disabled_or_deleted',
                             updated_at = ?2
                         WHERE id = ?1 AND status = 'queued'",
                        params![&row.id, now_unix],
                    )
                    .map_err(|e| map_rusqlite_err("cancel stale queued run", e))?;
                if changed > 0 {
                    report.cancelled_stale_queued += 1;
                }
                continue;
            }

            if routed_task_ids.contains(&row.task_id) {
                if let Some(lookup) = routed_lookups.get(&row.id) {
                    let routed_resolution = match lookup {
                        RoutedReceiptLookup::Found(state) => match state.as_str() {
                            "ready" | "sent" => Some(OrphanResolution::ReceiptRecovered),
                            "attempting" => Some(OrphanResolution::DeliveryUncertain),
                            _ => Some(OrphanResolution::Interrupted),
                        },
                        RoutedReceiptLookup::Unavailable => Some(OrphanResolution::Interrupted),
                        RoutedReceiptLookup::NotFound => None,
                    };
                    if let Some(res) = routed_resolution {
                        apply_queued_routed_resolution(
                            &tx,
                            &row,
                            res,
                            now_unix,
                            &now_rfc3339,
                            &mut report,
                        )?;
                        continue;
                    }
                }
            }

            if row.queue_deadline_at <= now_unix {
                let changed = tx
                    .execute(
                        "UPDATE cron_run_queue
                         SET status = 'queue_timed_out',
                             finished_at = ?2,
                             error = ?3,
                             notified_timeout = 1,
                             updated_at = ?2
                         WHERE id = ?1 AND status = 'queued'",
                        params![&row.id, now_unix, ERROR_QUEUE_TIMED_OUT],
                    )
                    .map_err(|e| map_rusqlite_err("timeout stale queued run", e))?;
                if changed > 0 {
                    if let Some(updated) = read_queued_run_in_tx(&tx, &row.id)? {
                        report.timed_out_queued.push(updated);
                    }
                }
                continue;
            }

            // Still valid: preserve enqueued_at & queue_deadline_at, clear
            // first_deferred_at so starvation tracking starts cleanly after boot.
            let changed = tx
                .execute(
                    "UPDATE cron_run_queue
                     SET first_deferred_at = NULL,
                         updated_at = ?2
                     WHERE id = ?1 AND status = 'queued'",
                    params![&row.id, now_unix],
                )
                .map_err(|e| map_rusqlite_err("recover valid queued run", e))?;
            if changed > 0 {
                if let Some(updated) = read_queued_run_in_tx(&tx, &row.id)? {
                    report.recovered_queued.push(updated);
                }
            }
        }

        commit_write_queue(tx)?;
        Ok(report)
    }

    /// Return a point-in-time snapshot of all `queued` and `running` entries
    /// (with 1-based queue positions and read-time `deferred_secs`).
    pub async fn active_queue_summary(
        &self,
        now_unix: i64,
    ) -> Result<QueueSummary, QueueStoreError> {
        let guard = self.conn.lock().await;
        verify_io_queue()?;

        let sql = format!(
            "SELECT {QUEUE_SELECT_COLS} FROM cron_run_queue
             WHERE status IN ('queued', 'running')
             ORDER BY priority DESC, enqueued_at ASC, id ASC"
        );
        let mut stmt = guard
            .prepare(&sql)
            .map_err(|e| map_rusqlite_err("prepare active_queue_summary", e))?;
        let rows = stmt
            .query_map([], row_to_queued_run)
            .map_err(|e| map_rusqlite_err("query active_queue_summary", e))?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|e| map_rusqlite_err("collect active_queue_summary", e))?;

        let mut summary = QueueSummary::default();
        let mut queued_pos: usize = 0;

        for row in rows {
            match row.status {
                QueueRunStatus::Running => {
                    summary.running_count += 1;
                    summary.per_task.insert(
                        row.task_id.clone(),
                        TaskQueueSnapshot {
                            run_id: row.id,
                            status: QueueRunStatus::Running,
                            enqueued_at: row.enqueued_at,
                            started_at: row.started_at,
                            first_deferred_at: row.first_deferred_at,
                            queue_position: None,
                            deferred_secs: None,
                        },
                    );
                }
                QueueRunStatus::Queued => {
                    summary.queued_count += 1;
                    queued_pos += 1;
                    if row.first_deferred_at.is_some() {
                        summary.deferred_count += 1;
                    }
                    summary.oldest_queued_at = Some(match summary.oldest_queued_at {
                        Some(prev) => prev.min(row.enqueued_at),
                        None => row.enqueued_at,
                    });
                    let deferred_secs = row
                        .first_deferred_at
                        .map(|first| now_unix.saturating_sub(first).max(0));
                    // Running takes display precedence over a queued resume for the same task.
                    summary
                        .per_task
                        .entry(row.task_id.clone())
                        .or_insert(TaskQueueSnapshot {
                            run_id: row.id,
                            status: QueueRunStatus::Queued,
                            enqueued_at: row.enqueued_at,
                            started_at: None,
                            first_deferred_at: row.first_deferred_at,
                            queue_position: Some(queued_pos),
                            deferred_secs,
                        });
                }
                _ => {}
            }
        }

        Ok(summary)
    }

    /// Fetch one queue row by `id`.
    pub async fn get_queued_run(
        &self,
        run_id: &str,
    ) -> Result<Option<QueuedRunRow>, QueueStoreError> {
        let guard = self.conn.lock().await;
        verify_io_queue()?;
        read_queued_run_in_tx(&guard, run_id)
    }

    /// Fetch recent queue rows for `task_id`, newest first.
    pub async fn list_runs_for_task(
        &self,
        task_id: &str,
        limit: usize,
    ) -> Result<Vec<QueuedRunRow>, QueueStoreError> {
        let guard = self.conn.lock().await;
        verify_io_queue()?;
        let sql = format!(
            "SELECT {QUEUE_SELECT_COLS} FROM cron_run_queue
             WHERE task_id = ?1
             ORDER BY enqueued_at DESC, id DESC
             LIMIT ?2"
        );
        let mut stmt = guard
            .prepare(&sql)
            .map_err(|e| map_rusqlite_err("prepare list_runs_for_task", e))?;
        let rows = stmt
            .query_map(params![task_id, limit as i64], row_to_queued_run)
            .map_err(|e| map_rusqlite_err("query list_runs_for_task", e))?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|e| map_rusqlite_err("collect list_runs_for_task", e))?;
        Ok(rows)
    }

    /// Delete terminal rows (`completed`, `failed`, `queue_timed_out`,
    /// `cancelled`) whose `finished_at < finished_before_unix`. Never deletes
    /// `queued` or `running` rows.
    pub async fn prune_terminal_runs(
        &self,
        finished_before_unix: i64,
    ) -> Result<usize, QueueStoreError> {
        let mut guard = self.conn.lock().await;
        let tx = begin_write_queue(&mut guard)?;
        let deleted = tx
            .execute(
                "DELETE FROM cron_run_queue
                 WHERE status IN ('completed', 'failed', 'queue_timed_out', 'cancelled')
                   AND finished_at IS NOT NULL
                   AND finished_at < ?1",
                params![finished_before_unix],
            )
            .map_err(|e| map_rusqlite_err("prune terminal queue runs", e))?;
        commit_write_queue(tx)?;
        Ok(deleted)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OrphanResolution {
    ReceiptRecovered,
    DeliveryUncertain,
    Interrupted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RoutedReceiptLookup {
    Found(String),
    NotFound,
    Unavailable,
}

fn load_recovery_candidates(
    conn: &Connection,
    worker_instance_id: &str,
) -> Result<(Vec<QueuedRunRow>, Vec<QueuedRunRow>, std::collections::BTreeSet<String>), QueueStoreError>
{
    let running_sql = format!(
        "SELECT {QUEUE_SELECT_COLS} FROM cron_run_queue
         WHERE status = 'running'
           AND (worker_instance_id IS NULL OR worker_instance_id != ?1)
         ORDER BY enqueued_at ASC, id ASC"
    );
    let mut running_stmt = conn
        .prepare(&running_sql)
        .map_err(|e| map_rusqlite_err("prepare recovery running query", e))?;
    let orphaned_running = running_stmt
        .query_map(params![worker_instance_id], row_to_queued_run)
        .map_err(|e| map_rusqlite_err("query recovery running rows", e))?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|e| map_rusqlite_err("collect recovery running rows", e))?;

    let queued_sql = format!(
        "SELECT {QUEUE_SELECT_COLS} FROM cron_run_queue
         WHERE status = 'queued'
         ORDER BY priority DESC, enqueued_at ASC, id ASC"
    );
    let mut queued_stmt = conn
        .prepare(&queued_sql)
        .map_err(|e| map_rusqlite_err("prepare recovery queued query", e))?;
    let pending_queued = queued_stmt
        .query_map([], row_to_queued_run)
        .map_err(|e| map_rusqlite_err("query recovery queued rows", e))?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|e| map_rusqlite_err("collect recovery queued rows", e))?;

    let mut routed_stmt = conn
        .prepare("SELECT cron_id FROM cron_routed_sources_v1")
        .map_err(|e| map_rusqlite_err("prepare routed sources query", e))?;
    let routed_task_ids: std::collections::BTreeSet<String> = routed_stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| map_rusqlite_err("query routed sources", e))?
        .collect::<rusqlite::Result<_>>()
        .map_err(|e| map_rusqlite_err("collect routed sources", e))?;

    Ok((orphaned_running, pending_queued, routed_task_ids))
}

fn lookup_routed_occurrence_state(
    home_dir: Option<&Path>,
    task_id: &str,
    slot_unix: i64,
) -> RoutedReceiptLookup {
    let Some(home) = home_dir else {
        return RoutedReceiptLookup::Unavailable;
    };
    let conn = match crate::session_origin::store::open_existing_sessions(
        home,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    ) {
        Ok(conn) => conn,
        Err(_) => match std::fs::symlink_metadata(home.join("sessions.db")) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return RoutedReceiptLookup::NotFound;
            }
            _ => return RoutedReceiptLookup::Unavailable,
        },
    };
    let _ = conn.busy_timeout(StdDuration::from_secs(5));
    let trigger_key = slot_unix.to_string();
    match conn
        .query_row(
            "SELECT state FROM routed_cron_occurrences_v1
             WHERE cron_id = ?1 AND trigger_kind = 'slot' AND trigger_key = ?2",
            params![task_id, trigger_key],
            |r| r.get::<_, String>(0),
        )
        .optional()
    {
        Ok(Some(state)) => RoutedReceiptLookup::Found(state),
        Ok(None) => RoutedReceiptLookup::NotFound,
        Err(err) if err.to_string().contains("no such table") => RoutedReceiptLookup::NotFound,
        Err(_) => RoutedReceiptLookup::Unavailable,
    }
}

fn apply_orphan_resolution(
    tx: &rusqlite::Transaction<'_>,
    row: &QueuedRunRow,
    resolution: OrphanResolution,
    now_unix: i64,
    now_rfc3339: &str,
    report: &mut StartupRecoveryReport,
) -> Result<(), QueueStoreError> {
    apply_routed_or_orphan_resolution(tx, row, "running", resolution, now_unix, now_rfc3339, report)
}

fn apply_queued_routed_resolution(
    tx: &rusqlite::Transaction<'_>,
    row: &QueuedRunRow,
    resolution: OrphanResolution,
    now_unix: i64,
    now_rfc3339: &str,
    report: &mut StartupRecoveryReport,
) -> Result<(), QueueStoreError> {
    apply_routed_or_orphan_resolution(tx, row, "queued", resolution, now_unix, now_rfc3339, report)
}

fn apply_routed_or_orphan_resolution(
    tx: &rusqlite::Transaction<'_>,
    row: &QueuedRunRow,
    expected_status: &str,
    resolution: OrphanResolution,
    now_unix: i64,
    now_rfc3339: &str,
    report: &mut StartupRecoveryReport,
) -> Result<(), QueueStoreError> {
    let advance_unix = row
        .scheduled_slot_unix
        .or(row.started_at)
        .unwrap_or(now_unix)
        .min(now_unix);

    match resolution {
        OrphanResolution::ReceiptRecovered => {
            let changed = tx
                .execute(
                    "UPDATE cron_run_queue
                     SET status = 'completed',
                         substatus = ?3,
                         finished_at = ?4,
                         updated_at = ?4
                     WHERE id = ?1 AND status = ?2",
                    params![
                        &row.id,
                        expected_status,
                        QueueRunSubstatus::CompletedViaReceiptRecovery.as_str(),
                        now_unix,
                    ],
                )
                .map_err(|e| map_rusqlite_err("mark receipt recovered", e))?;
            if changed > 0 {
                advance_task_last_run_at(tx, &row.task_id, advance_unix, now_rfc3339)?;
                if let Some(updated) = read_queued_run_in_tx(tx, &row.id)? {
                    report.recovered_via_receipt.push(updated);
                }
            }
        }
        OrphanResolution::DeliveryUncertain => {
            let changed = tx
                .execute(
                    "UPDATE cron_run_queue
                     SET status = 'completed',
                         substatus = ?3,
                         finished_at = ?4,
                         error = ?5,
                         updated_at = ?4
                     WHERE id = ?1 AND status = ?2",
                    params![
                        &row.id,
                        expected_status,
                        QueueRunSubstatus::DeliveryUncertain.as_str(),
                        now_unix,
                        DELIVERY_UNCERTAIN_ON_RESTART,
                    ],
                )
                .map_err(|e| map_rusqlite_err("mark delivery uncertain", e))?;
            if changed > 0 {
                let next_last_run = compute_monotonic_last_run_at(tx, &row.task_id, advance_unix)?;
                tx.execute(
                    "UPDATE cron_tasks
                     SET last_run_at = ?2,
                         last_delivery_status = 'delivery_failed',
                         last_delivery_reason = ?3,
                         last_error = ?3,
                         updated_at = ?4
                     WHERE id = ?1",
                    params![
                        &row.task_id,
                        next_last_run,
                        DELIVERY_UNCERTAIN_ON_RESTART,
                        now_rfc3339,
                    ],
                )
                .map_err(|e| map_rusqlite_err("surface delivery_uncertain on cron_tasks", e))?;
                if let Some(updated) = read_queued_run_in_tx(tx, &row.id)? {
                    report.delivery_uncertain.push(updated);
                }
            }
        }
        OrphanResolution::Interrupted => {
            let changed = tx
                .execute(
                    "UPDATE cron_run_queue
                     SET status = 'failed',
                         substatus = ?3,
                         finished_at = ?4,
                         error = ?5,
                         updated_at = ?4
                     WHERE id = ?1 AND status = ?2",
                    params![
                        &row.id,
                        expected_status,
                        QueueRunSubstatus::InterruptedByRestart.as_str(),
                        now_unix,
                        ERROR_INTERRUPTED_BY_RESTART,
                    ],
                )
                .map_err(|e| map_rusqlite_err("mark interrupted_by_restart", e))?;
            if changed > 0 {
                let next_last_run = compute_monotonic_last_run_at(tx, &row.task_id, advance_unix)?;
                tx.execute(
                    "UPDATE cron_tasks
                     SET last_run_at = ?2,
                         last_status = 'failure',
                         last_error = ?3,
                         run_count = run_count + 1,
                         failure_count = failure_count + 1,
                         updated_at = ?4
                     WHERE id = ?1",
                    params![
                        &row.task_id,
                        next_last_run,
                        ERROR_INTERRUPTED_BY_RESTART,
                        now_rfc3339,
                    ],
                )
                .map_err(|e| map_rusqlite_err("update cron_tasks on interrupted_by_restart", e))?;
                if let Some(updated) = read_queued_run_in_tx(tx, &row.id)? {
                    report.interrupted_running.push(updated);
                }
            }
        }
    }
    Ok(())
}

fn compute_monotonic_last_run_at(
    tx: &rusqlite::Transaction<'_>,
    task_id: &str,
    target_unix: i64,
) -> Result<String, QueueStoreError> {
    let existing: Option<String> = tx
        .query_row(
            "SELECT last_run_at FROM cron_tasks WHERE id = ?1",
            params![task_id],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()
        .map_err(|e| map_rusqlite_err("read existing last_run_at", e))?
        .flatten();
    let target_dt =
        chrono::DateTime::<Utc>::from_timestamp(target_unix, 0).unwrap_or_else(Utc::now);
    let chosen = existing
        .as_deref()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Utc))
        .map(|prev| prev.max(target_dt))
        .unwrap_or(target_dt);
    Ok(chosen.to_rfc3339())
}

fn advance_task_last_run_at(
    tx: &rusqlite::Transaction<'_>,
    task_id: &str,
    target_unix: i64,
    now_rfc3339: &str,
) -> Result<(), QueueStoreError> {
    let next_last_run = compute_monotonic_last_run_at(tx, task_id, target_unix)?;
    tx.execute(
        "UPDATE cron_tasks
         SET last_run_at = ?2,
             updated_at = ?3
         WHERE id = ?1",
        params![task_id, next_last_run, now_rfc3339],
    )
    .map_err(|e| map_rusqlite_err("advance last_run_at", e))?;
    Ok(())
}

fn read_queued_run_in_tx(
    conn: &Connection,
    run_id: &str,
) -> Result<Option<QueuedRunRow>, QueueStoreError> {
    let sql = format!("SELECT {QUEUE_SELECT_COLS} FROM cron_run_queue WHERE id = ?1");
    conn.query_row(&sql, params![run_id], row_to_queued_run)
        .optional()
        .map_err(|e| map_rusqlite_err("read queued run", e))
}

fn row_to_queued_run(row: &rusqlite::Row<'_>) -> rusqlite::Result<QueuedRunRow> {
    let trigger_raw: String = row.get(2)?;
    let trigger_source = QueueTriggerSource::parse(&trigger_raw).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            2,
            rusqlite::types::Type::Text,
            format!("invalid trigger_source: {trigger_raw}").into(),
        )
    })?;

    let status_raw: String = row.get(6)?;
    let status = QueueRunStatus::parse(&status_raw).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            6,
            rusqlite::types::Type::Text,
            format!("invalid queue status: {status_raw}").into(),
        )
    })?;

    let substatus_raw: Option<String> = row.get(7)?;
    let substatus = match substatus_raw {
        Some(raw) => Some(QueueRunSubstatus::parse(&raw).ok_or_else(|| {
            rusqlite::Error::FromSqlConversionFailure(
                7,
                rusqlite::types::Type::Text,
                format!("invalid queue substatus: {raw}").into(),
            )
        })?),
        None => None,
    };

    let notified_int: i64 = row.get(16)?;

    Ok(QueuedRunRow {
        id: row.get(0)?,
        task_id: row.get(1)?,
        trigger_source,
        scheduled_slot_unix: row.get(3)?,
        dedupe_key: row.get(4)?,
        priority: row.get(5)?,
        status,
        substatus,
        enqueued_at: row.get(8)?,
        queue_deadline_at: row.get(9)?,
        first_deferred_at: row.get(10)?,
        started_at: row.get(11)?,
        finished_at: row.get(12)?,
        worker_instance_id: row.get(13)?,
        owner_user_id: row.get(14)?,
        error: row.get(15)?,
        notified_timeout: notified_int != 0,
        delivery_slot_json: row.get(17)?,
        updated_at: row.get(18)?,
    })
}

fn unix_to_rfc3339(unix_secs: i64) -> String {
    chrono::DateTime::<Utc>::from_timestamp(unix_secs, 0)
        .unwrap_or_else(Utc::now)
        .to_rfc3339()
}

fn verify_io_queue() -> Result<(), QueueStoreError> {
    verify_io().map_err(QueueStoreError::Authority)
}

fn begin_write_queue(conn: &mut Connection) -> Result<rusqlite::Transaction<'_>, QueueStoreError> {
    verify_io_queue()?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| map_rusqlite_err("begin immediate queue write", e))?;
    verify_io_queue()?;
    Ok(tx)
}

fn commit_write_queue(tx: rusqlite::Transaction<'_>) -> Result<(), QueueStoreError> {
    verify_io_queue()?;
    tx.commit()
        .map_err(|e| map_rusqlite_err("commit queue write", e))
}

fn map_rusqlite_err(context: &str, err: rusqlite::Error) -> QueueStoreError {
    match err.sqlite_error_code() {
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked) => {
            QueueStoreError::Busy(format!("{context}: {err}"))
        }
        _ => QueueStoreError::Storage(format!("{context}: {err}")),
    }
}
