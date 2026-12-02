//! Durable per-run step-event store (G12 run inspector upgrade).
//!
//! The live `StepTracker` step stream and `TodoWrite` progress boards were
//! previously ephemeral — streamed to channel edit-in-place / WebChat frames
//! and gone. This module persists those events into `<home>/run_steps.db`
//! (SQLite, WAL, owner-only permissions like the other gateway stores) so
//! `runs.get` can replay real tool steps and todo snapshots.
//!
//! Design constraints (all deliberate):
//! - **Best-effort writes.** The reply flow must NEVER block or fail because
//!   of this store: open/insert errors are logged at `debug` and dropped.
//! - **Bounded.** Retention is pruned *on the write path* (every
//!   [`PRUNE_EVERY_INSERTS`]th insert) — no new background scheduler. Rows
//!   older than [`RETENTION_DAYS`] days are deleted globally, and each agent
//!   is capped at [`PER_AGENT_ROW_CAP`] most-recent rows.
//! - **No secrets on disk.** `payload_preview` comes from the same
//!   already-rendered progress labels the live stream shows, additionally
//!   passed through [`mask_secretish`] (values following secret-ish keys are
//!   redacted) and capped via `truncate_chars` (never byte slicing).
//! - Parameterized SQL only; idempotent schema (`CREATE TABLE IF NOT EXISTS`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use rusqlite::{Connection, params};
use tracing::debug;

/// Event kinds persisted by this store. `runs.get` renders these
/// kind-appropriately; anything else would be dishonest to claim.
pub const KIND_TOOL_STEP: &str = "tool_step";
pub const KIND_TODO_UPDATE: &str = "todo_update";
/// One row per reply turn that thought: seconds and token count only
/// (`思考 8 秒 · 1,240 token`). Thinking text is never stored.
pub const KIND_THINKING: &str = "thinking";
pub(crate) const KIND_COMPUTER_WATCH: &str = "computer_watch";

/// Days of history kept (time-based retention).
pub const RETENTION_DAYS: i64 = 7;
/// Max rows kept per agent (size-based retention).
pub const PER_AGENT_ROW_CAP: usize = 10_000;
/// Prune is piggybacked on every Nth insert (no dedicated scheduler).
pub const PRUNE_EVERY_INSERTS: u64 = 1_000;

/// CJK-safe char caps (project convention 1 — never raw byte slicing).
const LABEL_CHAR_CAP: usize = 120;
const PAYLOAD_PREVIEW_CHAR_CAP: usize = 500;

/// One cron/dispatch invocation row (`dispatch_runs`), for the `runs.list`
/// merge — the scheduled-run twin of the session-folded channel runs.
#[derive(Debug, Clone, PartialEq)]
pub struct DispatchRunRow {
    pub id: i64,
    pub agent_id: String,
    /// `RequestType::as_str()` — "cron" | "dispatch".
    pub source: String,
    pub started_at: String,
    pub ended_at: String,
    /// "completed" | "error".
    pub status: String,
    pub preview_in: String,
    pub preview_out: String,
    pub step_count: usize,
    /// Goal-loop linkage parsed from the dispatch prompt marker
    /// (`[goal-loop task_id=<uuid> iter=<n>]`) at record time — `None` for
    /// cron runs and non-goal dispatches. Previously run ↔ round could only
    /// be joined by string-parsing the masked preview after the fact.
    pub task_id: Option<String>,
    pub round: Option<i64>,
}

/// Row mapper shared by [`RunStepStore::list_dispatch_runs`] and
/// [`RunStepStore::get_dispatch_run`] (identical column order).
fn map_dispatch_run(row: &rusqlite::Row<'_>) -> rusqlite::Result<DispatchRunRow> {
    Ok(DispatchRunRow {
        id: row.get(0)?,
        agent_id: row.get(1)?,
        source: row.get(2)?,
        started_at: row.get(3)?,
        ended_at: row.get(4)?,
        status: row.get(5)?,
        preview_in: row.get(6)?,
        preview_out: row.get(7)?,
        step_count: row.get::<_, i64>(8)?.max(0) as usize,
        task_id: row.get(9)?,
        round: row.get(10)?,
    })
}

/// One persisted step row, as read back for `runs.get`.
#[derive(Debug, Clone, PartialEq)]
pub struct RunStepRow {
    pub agent_id: String,
    /// Channel session key ("telegram:12345", …) — matches `sessions.db` ids.
    pub session_key: String,
    /// RFC3339 UTC.
    pub ts: String,
    /// [`KIND_TOOL_STEP`] | [`KIND_TODO_UPDATE`] | [`KIND_THINKING`].
    pub kind: String,
    /// Tool name for tool steps; "done/total" for todo boards.
    pub label: String,
    /// Already-rendered, secret-masked, char-capped preview.
    pub payload_preview: String,
    /// Per-invocation monotonic sequence (orders ties within one second).
    pub seq: i64,
}

/// SQLite-backed store. Same idioms as `approval.rs` / `custom_skills.rs`:
/// WAL + `busy_timeout`, self-healing schema, parameterized SQL only. Uses a
/// `std::sync::Mutex` (never held across an await) because appends happen
/// inline in the CLI streaming loop and must stay cheap.
pub struct RunStepStore {
    home: Option<PathBuf>,
    conn: Mutex<Connection>,
    /// Total inserts through this handle — drives piggybacked pruning.
    insert_count: AtomicU64,
}

impl RunStepStore {
    /// Host context only: preserve the complete bounded signature, without the
    /// generic prose masking/truncation which would corrupt navigation context.
    pub(crate) fn append_computer_watch(&self, home: &Path, agent: &str, run: &str, href: &str) -> Result<(), String> {
        if run.len() != 32 || !run.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
            return Err("invalid host run".into());
        }
        let token = href.strip_prefix(&format!("/computer/{agent}?l=")).ok_or("invalid watch path")?;
        let claims = crate::computer_watch_links::verify_at(home, token, chrono::Utc::now().timestamp())?;
        if claims.agent_id != agent { return Err("invalid watch agent".into()); }
        self.lock().execute(
            "INSERT INTO run_steps(agent_id,session_key,ts,kind,label,payload_preview,seq) VALUES(?1,?2,?3,?4,?5,?6,0)",
            params![agent,format!("computer-run:{run}"),chrono::Utc::now().to_rfc3339(),KIND_COMPUTER_WATCH,"已開啟瀏覽器",href],
        ).map_err(|_| "watch event unavailable")?;
        if (self.insert_count.fetch_add(1, Ordering::Relaxed) + 1) % PRUNE_EVERY_INSERTS == 0 {
            let _ = self.prune(agent);
        }
        Ok(())
    }

    /// Join only the host run key that actually produced this numeric run row.
    pub(crate) fn attach_computer_watches(&self, agent: &str, host_run: &str, run_id: i64) -> Result<(), String> {
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(|_| "watch event unavailable")?;
        let changed = tx.execute(
            "UPDATE run_steps SET session_key=?1 WHERE agent_id=?2 AND session_key=?3 AND kind=?4
             AND EXISTS(SELECT 1 FROM dispatch_runs WHERE id=?5 AND agent_id=?2)",
            params![format!("dispatch:{run_id}"),agent,format!("computer-run:{host_run}"),KIND_COMPUTER_WATCH,run_id],
        ).map_err(|_| "watch event unavailable")?;
        tx.execute("UPDATE dispatch_runs SET step_count=step_count+?1 WHERE id=?2 AND agent_id=?3",
            params![changed as i64,run_id,agent]).map_err(|_| "watch event unavailable")?;
        tx.commit().map_err(|_| "watch event unavailable".into())
    }

    /// Open (or create) `<home>/run_steps.db`.
    pub fn open(home_dir: &Path) -> Result<Self, String> {
        let db_path = home_dir.join("run_steps.db");
        let conn = Connection::open(&db_path).map_err(|e| format!("open run_steps store: {e}"))?;
        Self::init_schema(&conn)?;
        // Owner-only, like the sibling session/key stores (0600). Best-effort
        // on non-unix (no mode bits there).
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(Self {
            home: Some(home_dir.to_path_buf()),
            conn: Mutex::new(conn),
            insert_count: AtomicU64::new(0),
        })
    }

    /// In-memory store for tests (no file, no WAL persistence).
    pub fn open_in_memory() -> Result<Self, String> {
        let conn = Connection::open_in_memory().map_err(|e| format!("open in-memory: {e}"))?;
        Self::init_schema(&conn)?;
        Ok(Self {
            home: None,
            conn: Mutex::new(conn),
            insert_count: AtomicU64::new(0),
        })
    }

    fn init_schema(conn: &Connection) -> Result<(), String> {
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA busy_timeout=5000;

             CREATE TABLE IF NOT EXISTS run_steps (
                 id              INTEGER PRIMARY KEY AUTOINCREMENT,
                 agent_id        TEXT NOT NULL,
                 session_key     TEXT NOT NULL,
                 ts              TEXT NOT NULL,
                 kind            TEXT NOT NULL,
                 label           TEXT NOT NULL,
                 payload_preview TEXT NOT NULL DEFAULT '',
                 seq             INTEGER NOT NULL DEFAULT 0
             );

             CREATE INDEX IF NOT EXISTS idx_run_steps_session ON run_steps(session_key, id);
             CREATE INDEX IF NOT EXISTS idx_run_steps_agent   ON run_steps(agent_id, id);
             CREATE INDEX IF NOT EXISTS idx_run_steps_ts      ON run_steps(ts);

             CREATE TABLE IF NOT EXISTS channel_run_failures (
                 session_key TEXT NOT NULL,
                 user_message_id INTEGER NOT NULL,
                 ended_at TEXT NOT NULL,
                 PRIMARY KEY(session_key, user_message_id)
             );

             CREATE TABLE IF NOT EXISTS dispatch_runs (
                 id          INTEGER PRIMARY KEY AUTOINCREMENT,
                 agent_id    TEXT NOT NULL,
                 source      TEXT NOT NULL,
                 started_at  TEXT NOT NULL,
                 ended_at    TEXT NOT NULL,
                 status      TEXT NOT NULL,
                 preview_in  TEXT NOT NULL DEFAULT '',
                 preview_out TEXT NOT NULL DEFAULT '',
                 step_count  INTEGER NOT NULL DEFAULT 0
             );
             CREATE INDEX IF NOT EXISTS idx_dispatch_runs_agent ON dispatch_runs(agent_id, id);",
        )
        .map_err(|e| format!("init run_steps schema: {e}"))?;
        // 2026-08-14 additive columns: durable run ↔ goal-round linkage.
        let existing: std::collections::HashSet<String> = {
            let mut stmt = conn
                .prepare("PRAGMA table_info(dispatch_runs)")
                .map_err(|e| format!("pragma dispatch_runs: {e}"))?;
            stmt.query_map([], |r| r.get::<_, String>(1))
                .map_err(|e| format!("query dispatch_runs info: {e}"))?
                .collect::<Result<std::collections::HashSet<_>, _>>()
                .map_err(|e| format!("collect dispatch_runs info: {e}"))?
        };
        for (col, ddl) in [("task_id", "task_id TEXT"), ("round", "round INTEGER")] {
            if !existing.contains(col) {
                conn.execute(&format!("ALTER TABLE dispatch_runs ADD COLUMN {ddl}"), [])
                    .map_err(|e| format!("add dispatch_runs column {col}: {e}"))?;
            }
        }
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_dispatch_runs_task ON dispatch_runs(task_id, id)",
            [],
        )
        .map_err(|e| format!("index dispatch_runs task: {e}"))?;
        Ok(())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        // A poisoned lock only means another thread panicked mid-query; the
        // connection itself is still usable — recover instead of propagating.
        self.conn.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Append outbound-gated metadata only. Model-authored tool/todo values
    /// must first pass `thinking::step` (dispatch uses `DispatchStepGate`).
    /// Label/preview are masked and capped again here as defense in depth.
    /// Every [`PRUNE_EVERY_INSERTS`]th insert also prunes the writing agent.
    pub fn append(
        &self,
        agent_id: &str,
        session_key: &str,
        kind: &str,
        label: &str,
        payload_preview: &str,
        seq: i64,
    ) -> Result<(), String> {
        self.append_at(
            agent_id,
            session_key,
            kind,
            label,
            payload_preview,
            seq,
            chrono::Utc::now(),
        )
    }

    /// [`Self::append`] with an explicit event time — for a row written
    /// after the fact that must still sort (and fall) inside its run's
    /// window, e.g. the per-turn thinking summary.
    #[allow(clippy::too_many_arguments)]
    pub fn append_at(
        &self,
        agent_id: &str,
        session_key: &str,
        kind: &str,
        label: &str,
        payload_preview: &str,
        seq: i64,
        at: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), String> {
        let ts = at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let label = duduclaw_core::truncate_chars(&mask_secretish(label), LABEL_CHAR_CAP);
        let preview = duduclaw_core::truncate_chars(
            &mask_secretish(payload_preview),
            PAYLOAD_PREVIEW_CHAR_CAP,
        );
        {
            let conn = self.lock();
            conn.execute(
                "INSERT INTO run_steps (agent_id, session_key, ts, kind, label, payload_preview, seq)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![agent_id, session_key, ts, kind, label, preview, seq],
            )
            .map_err(|e| format!("insert run step: {e}"))?;
        }
        if kind == KIND_TOOL_STEP && !session_key.starts_with("dispatch:") {
            if let Some(home) = &self.home {
                let user_row = crate::memory_provenance::TURN_USER_MESSAGE
                    .try_with(|turn| turn.as_ref().map(|(seq, _)| *seq)).ok().flatten();
                // Pin the host's invocation row. Never fall back to the latest
                // user message: another turn can be stored while this CLI runs,
                // and a hidden/undone turn must not attach to an older run.
                // Open sessions.db only when a live selector already names this
                // candidate. A subscriber still has to pass the visibility query
                // before the step is published.
                if let Some(row) = user_row {
                    let candidate = format!("{session_key}#{row}");
                    if crate::live_events::has_run_subscriber(home, &candidate) {
                        let run_id = Connection::open_with_flags(
                            home.join("sessions.db"),
                            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                        )
                        .ok()
                        .and_then(|conn| {
                            conn.query_row(
                                "SELECT m.id FROM session_messages m JOIN sessions s ON s.id=m.session_id
                                 WHERE m.session_id=?1 AND s.agent_id=?2 AND m.id=?3 AND m.role='user'
                                   AND COALESCE(m.hidden,0)=0 AND m.undone_at IS NULL",
                                params![session_key, agent_id, row],
                                |r| r.get::<_, i64>(0),
                            )
                            .ok()
                        })
                        .map(|id| format!("{session_key}#{id}"));
                        if let Some(run_id) = run_id {
                            crate::live_events::publish_step(home, agent_id, &run_id, &label, "started");
                        }
                    }
                }
            }
        }
        let n = self.insert_count.fetch_add(1, Ordering::Relaxed) + 1;
        if n % PRUNE_EVERY_INSERTS == 0 {
            // Retention errors must not fail the write that triggered them.
            if let Err(e) = self.prune(agent_id) {
                debug!(error = %e, "run_steps prune failed (ignored)");
            }
        }
        Ok(())
    }

    /// Fire-and-forget append for the reply hot path: any error is logged at
    /// `debug` and dropped — the streaming loop never sees a failure.
    pub fn append_best_effort(
        &self,
        agent_id: &str,
        session_key: &str,
        kind: &str,
        label: &str,
        payload_preview: &str,
        seq: i64,
    ) {
        if let Err(e) = self.append(agent_id, session_key, kind, label, payload_preview, seq) {
            debug!(error = %e, kind, "run_steps append failed (dropped, best-effort)");
        }
    }

    /// Best-effort [`Self::append_at`].
    #[allow(clippy::too_many_arguments)]
    pub fn append_at_best_effort(
        &self,
        agent_id: &str,
        session_key: &str,
        kind: &str,
        label: &str,
        payload_preview: &str,
        seq: i64,
        at: chrono::DateTime<chrono::Utc>,
    ) {
        if let Err(e) =
            self.append_at(agent_id, session_key, kind, label, payload_preview, seq, at)
        {
            debug!(error = %e, kind, "run_steps append failed (dropped, best-effort)");
        }
    }

    /// Record the terminal failure of one exact conversation turn. A failed
    /// spawn has no assistant row, so session folding alone cannot close it.
    pub(crate) fn record_channel_failure(&self, session: &str, message_id: i64) -> Result<(), String> {
        self.lock().execute(
            "INSERT OR IGNORE INTO channel_run_failures(session_key,user_message_id,ended_at) VALUES(?1,?2,?3)",
            params![session, message_id, chrono::Utc::now().to_rfc3339()],
        ).map(|_| ()).map_err(|e| format!("record channel run failure: {e}"))
    }

    pub(crate) fn channel_failure_end(&self, session: &str, message_id: i64) -> Option<String> {
        self.lock().query_row(
            "SELECT ended_at FROM channel_run_failures WHERE session_key=?1 AND user_message_id=?2",
            params![session, message_id], |r| r.get(0),
        ).ok()
    }

    /// Record one finished cron/dispatch invocation (LWM D4 observability
    /// gap: 202 intraday cron runs, zero rows anywhere the dashboard could
    /// read). Inserts the run row, then one `tool_step` per collected native
    /// tool event under session_key `dispatch:<run_id>` so `runs.get` can
    /// replay them with the existing step query. `steps` must come from the
    /// invocation's `DispatchStepGate`, never raw native evidence.
    /// Dispatch retains no argument summaries. Previews are secret-masked
    /// + char-capped like every other write here. Returns the run id.
    #[allow(clippy::too_many_arguments)]
    pub fn record_dispatch_run(
        &self,
        agent_id: &str,
        source: &str,
        started_at: &str,
        ended_at: &str,
        status: &str,
        preview_in: &str,
        preview_out: &str,
        steps: &[(String, bool)],
    ) -> Result<i64, String> {
        // Parse the goal-loop marker off the RAW prompt (before masking /
        // truncation can mangle it) so the run row carries a durable
        // task/round linkage instead of leaving consumers to string-parse.
        let (task_id, round) =
            match crate::dispatcher::goal_marker_linkage_for_display(preview_in) {
                Some((t, r)) => (Some(t.to_string()), Some(r as i64)),
                None => (None, None),
            };
        let preview_in =
            duduclaw_core::truncate_chars(&mask_secretish(preview_in), PAYLOAD_PREVIEW_CHAR_CAP);
        let preview_out =
            duduclaw_core::truncate_chars(&mask_secretish(preview_out), PAYLOAD_PREVIEW_CHAR_CAP);
        let run_id: i64 = {
            let conn = self.lock();
            conn.execute(
                "INSERT INTO dispatch_runs
                 (agent_id, source, started_at, ended_at, status, preview_in, preview_out,
                  step_count, task_id, round)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    agent_id,
                    source,
                    started_at,
                    ended_at,
                    status,
                    preview_in,
                    preview_out,
                    steps.len() as i64,
                    task_id,
                    round
                ],
            )
            .map_err(|e| format!("insert dispatch run: {e}"))?;
            conn.last_insert_rowid()
        };
        let session_key = format!("dispatch:{run_id}");
        for (seq, (tool_name, success)) in steps.iter().enumerate() {
            let label = if *success {
                tool_name.clone()
            } else {
                format!("{tool_name} ❌")
            };
            self.append_best_effort(
                agent_id,
                &session_key,
                KIND_TOOL_STEP,
                &label,
                "",
                seq as i64,
            );
        }
        Ok(run_id)
    }

    /// Newest dispatch runs, optionally agent-scoped, for the `runs.list`
    /// merge. Retention rides on the run_steps prune cycle (see [`prune`]).
    pub fn list_dispatch_runs(
        &self,
        agent_filter: &str,
        limit: usize,
    ) -> Result<Vec<DispatchRunRow>, String> {
        let conn = self.lock();
        let sql = "SELECT id, agent_id, source, started_at, ended_at, status, preview_in,
                          preview_out, step_count, task_id, round
                   FROM dispatch_runs
                   WHERE (?1 = '' OR agent_id = ?1)
                   ORDER BY id DESC LIMIT ?2";
        let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![agent_filter, limit as i64], map_dispatch_run)
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        Ok(rows)
    }

    /// Every dispatch run recorded for one goal task, oldest first — the
    /// `tasks.timeline` join (durable, no string parsing).
    pub fn list_dispatch_runs_for_task(
        &self,
        task_id: &str,
        limit: usize,
    ) -> Result<Vec<DispatchRunRow>, String> {
        let conn = self.lock();
        let sql = "SELECT id, agent_id, source, started_at, ended_at, status, preview_in,
                          preview_out, step_count, task_id, round
                   FROM dispatch_runs WHERE task_id = ?1
                   ORDER BY id ASC LIMIT ?2";
        let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![task_id, limit as i64], map_dispatch_run)
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        Ok(rows)
    }

    /// One dispatch run by id, for `runs.get`'s `dispatch:<id>` branch.
    pub fn get_dispatch_run(&self, id: i64) -> Result<Option<DispatchRunRow>, String> {
        let conn = self.lock();
        let sql = "SELECT id, agent_id, source, started_at, ended_at, status, preview_in,
                          preview_out, step_count, task_id, round
                   FROM dispatch_runs WHERE id = ?1";
        match conn.query_row(sql, params![id], map_dispatch_run) {
            Ok(row) => Ok(Some(row)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    /// Retention: delete rows older than [`RETENTION_DAYS`] (all agents —
    /// one cheap indexed range delete) and cap **every** agent at
    /// [`PER_AGENT_ROW_CAP`] most-recent rows.
    ///
    /// The cap sweep is global (partitioned by `agent_id`), not scoped to the
    /// caller: the insert counter that triggers pruning is shared across all
    /// agents, so a hot agent would otherwise advance the counter while a cold
    /// agent's own rows never trigger a cap sweep and could grow unbounded
    /// between the 7-day age prunes. `agent_id` is retained in the signature
    /// only for call-site clarity/tests; it does not scope the delete.
    pub fn prune(&self, _agent_id: &str) -> Result<usize, String> {
        let cutoff = (chrono::Utc::now() - chrono::Duration::days(RETENTION_DAYS))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let conn = self.lock();
        let by_age = conn
            .execute("DELETE FROM run_steps WHERE ts < ?1", params![cutoff])
            .map_err(|e| format!("prune run_steps by age: {e}"))?;
        let by_cap = conn
            .execute(
                "DELETE FROM run_steps WHERE id IN (
                     SELECT id FROM (
                         SELECT id, ROW_NUMBER() OVER (
                             PARTITION BY agent_id ORDER BY id DESC
                         ) AS rn FROM run_steps
                     ) WHERE rn > ?1
                 )",
                params![PER_AGENT_ROW_CAP as i64],
            )
            .map_err(|e| format!("prune run_steps by cap: {e}"))?;
        // Dispatch-run rows ride the same age-based retention (their step
        // rows are already covered by the two deletes above).
        let _ = conn.execute(
            "DELETE FROM dispatch_runs WHERE started_at < ?1",
            params![cutoff],
        );
        let _ = conn.execute("DELETE FROM channel_run_failures WHERE ended_at < ?1", params![cutoff]);
        Ok(by_age + by_cap)
    }

    /// Most-recent rows for one session key (newest-first in SQL, returned
    /// oldest-first for chronological merging). `runs.get` window-filters the
    /// result with its own timestamp parsing.
    pub fn recent_for_session(
        &self,
        session_key: &str,
        cap: usize,
    ) -> Result<Vec<RunStepRow>, String> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT agent_id, session_key, ts, kind, label, payload_preview, seq
                 FROM run_steps WHERE session_key = ?1
                 ORDER BY id DESC LIMIT ?2",
            )
            .map_err(|e| format!("prepare recent_for_session: {e}"))?;
        let mut rows = stmt
            .query_map(params![session_key, cap as i64], |row| {
                Ok(RunStepRow {
                    agent_id: row.get(0)?,
                    session_key: row.get(1)?,
                    ts: row.get(2)?,
                    kind: row.get(3)?,
                    label: row.get(4)?,
                    payload_preview: row.get(5)?,
                    seq: row.get(6)?,
                })
            })
            .map_err(|e| format!("query recent_for_session: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("collect recent_for_session: {e}"))?;
        rows.reverse(); // oldest-first
        Ok(rows)
    }

    /// Most-recent `tool_step` metadata `(session_key, ts)` — the cheap
    /// projection `runs.list` uses to count real steps per run window.
    /// Empty `agent_filter` means all agents (mirrors `query_run_msg_rows`).
    pub fn recent_tool_step_meta(
        &self,
        agent_filter: &str,
        cap: usize,
    ) -> Result<Vec<(String, String)>, String> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT session_key, ts FROM run_steps
                 WHERE kind = ?1 AND (?2 = '' OR agent_id = ?2)
                 ORDER BY id DESC LIMIT ?3",
            )
            .map_err(|e| format!("prepare recent_tool_step_meta: {e}"))?;
        let rows = stmt
            .query_map(params![KIND_TOOL_STEP, agent_filter, cap as i64], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|e| format!("query recent_tool_step_meta: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("collect recent_tool_step_meta: {e}"))?;
        Ok(rows)
    }

    #[cfg(test)]
    fn row_count(&self) -> usize {
        let conn = self.lock();
        conn.query_row("SELECT COUNT(*) FROM run_steps", [], |r| r.get::<_, i64>(0))
            .unwrap_or(0) as usize
    }
}

// ── Shared per-home handle (opened once, reused by every reply turn) ──

fn store_cache() -> &'static Mutex<HashMap<PathBuf, Arc<RunStepStore>>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, Arc<RunStepStore>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Shared store handle for `home_dir`. Open failure ⇒ `None` (logged at
/// `debug`) — callers skip persistence, never fail the reply.
pub fn shared_store(home_dir: &Path) -> Option<Arc<RunStepStore>> {
    {
        let cache = store_cache().lock().unwrap_or_else(|p| p.into_inner());
        if let Some(store) = cache.get(home_dir) {
            return Some(store.clone());
        }
    }
    // Open outside the lock (filesystem I/O), then publish.
    match RunStepStore::open(home_dir) {
        Ok(store) => {
            let arc = Arc::new(store);
            let mut cache = store_cache().lock().unwrap_or_else(|p| p.into_inner());
            Some(cache.entry(home_dir.to_path_buf()).or_insert(arc).clone())
        }
        Err(e) => {
            debug!(error = %e, "run_steps store unavailable — step persistence skipped");
            None
        }
    }
}

// ── Secret masking ──────────────────────────────────────────

/// Keys whose following value is redacted in previews. Matched
/// case-insensitively as substrings of the key token — previews are
/// human-facing breadcrumbs, so over-masking a value is always safer than
/// persisting a credential.
const SECRETISH_KEYS: &[&str] = &[
    "token",
    "secret",
    "passwd",
    "password",
    "api_key",
    "apikey",
    "authorization",
    "bearer",
    "credential",
    "private_key",
];

/// Mask values that follow secret-ish key indicators in an arbitrary
/// already-rendered label (e.g. a Bash `command` summary like
/// `curl -H "Authorization: Bearer sk-…"`). Values end at whitespace or a
/// closing quote. Pure, allocation-light, no regex dependency.
pub(crate) fn mask_secretish(s: &str) -> String {
    if s.len() > duduclaw_security::credential_detect::MAX_SCAN_BYTES {
        return duduclaw_security::credential_detect::UNAVAILABLE_MASK.into();
    }
    let Ok(findings) = duduclaw_security::credential_detect::detect(s) else {
        return duduclaw_security::credential_detect::UNAVAILABLE_MASK.into();
    };
    // Mask complete structures before the key scanner can split their values.
    // Existing display markers are excluded by detect and stay byte-identical.
    let mut masked = String::with_capacity(s.len());
    let mut cursor = 0;
    for finding in findings {
        masked.push_str(&s[cursor..finding.span.start]);
        masked.push_str("[REDACTED]");
        cursor = finding.span.end;
    }
    masked.push_str(&s[cursor..]);
    let s = masked.as_str();
    let mut out = String::with_capacity(s.len());
    let mut end = 0;
    for span in duduclaw_core::secret_redact::redaction_placeholder_ranges(s) {
        out.push_str(&mask_secretish_values(&s[end..span.start]));
        out.push_str(&s[span.clone()]);
        end = span.end;
    }
    out.push_str(&mask_secretish_values(&s[end..]));
    duduclaw_security::credential_detect::mask(&out)
}

fn mask_secretish_values(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while !rest.is_empty() {
        // Find the earliest secret-ish key occurrence (case-insensitive).
        let lower = rest.to_lowercase();
        let hit = SECRETISH_KEYS
            .iter()
            .filter_map(|k| lower.find(*k).map(|pos| (pos, k.len())))
            .min_by_key(|(pos, _)| *pos);
        let Some((pos, key_len)) = hit else {
            out.push_str(rest);
            break;
        };
        // `lower` and `rest` have identical char/byte structure only for
        // ASCII; to stay boundary-safe on CJK input, re-check the boundary.
        if !rest.is_char_boundary(pos) || !rest.is_char_boundary(pos + key_len) {
            // Multi-byte case-fold shifted offsets — bail out conservatively
            // by masking nothing further (labels are already short).
            out.push_str(rest);
            break;
        }
        out.push_str(&rest[..pos + key_len]);
        rest = &rest[pos + key_len..];
        // Skip separators between the key and its value (`: `, `=`, `" `…).
        let after_sep = rest
            .find(|c: char| !matches!(c, ':' | '=' | ' ' | '"' | '\''))
            .unwrap_or(rest.len());
        out.push_str(&rest[..after_sep]);
        rest = &rest[after_sep..];
        // Redact the value: everything up to whitespace / quote / `&`. A
        // scheme word that is itself a secret-ish key ("Bearer" after
        // "Authorization:") is kept and the token AFTER it is redacted —
        // otherwise `Authorization: Bearer sk-…` would consume "Bearer" as
        // the value and leak the real credential.
        loop {
            let val_end = rest
                .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '&'))
                .unwrap_or(rest.len());
            if val_end == 0 {
                break;
            }
            let token = &rest[..val_end];
            if SECRETISH_KEYS.contains(&token.to_lowercase().as_str()) {
                out.push_str(token);
                rest = &rest[val_end..];
                let sep = rest
                    .find(|c: char| !matches!(c, ':' | '=' | ' ' | '"' | '\''))
                    .unwrap_or(rest.len());
                out.push_str(&rest[..sep]);
                rest = &rest[sep..];
                continue;
            }
            out.push_str("[REDACTED]");
            rest = &rest[val_end..];
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_channel_turn_has_one_stable_end_and_does_not_close_another_turn() {
        let store = RunStepStore::open_in_memory().unwrap();
        store.record_channel_failure("webchat:visitor", 42).unwrap();
        let end = store.channel_failure_end("webchat:visitor", 42).unwrap();
        assert!(chrono::DateTime::parse_from_rfc3339(&end).is_ok());
        store.record_channel_failure("webchat:visitor", 42).unwrap();
        assert_eq!(store.channel_failure_end("webchat:visitor", 42), Some(end));
        assert!(store.channel_failure_end("webchat:visitor", 43).is_none());
        assert!(store.channel_failure_end("webchat:other", 42).is_none());
    }

    #[test]
    fn host_browser_step_preserves_signed_context_and_joins_only_its_run() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join(".keyfile"), [42;32]).unwrap();
        duduclaw_core::platform::set_owner_only(&home.path().join(".keyfile")).unwrap();
        let store = RunStepStore::open_in_memory().unwrap();
        let agent = "a".repeat(64);
        let host_run = "0123456789abcdef0123456789abcdef";
        let token = crate::computer_watch_links::issue_at(home.path(), &agent,
            "cu-0123456789abcdef0123456789abcdef",chrono::Utc::now().timestamp(),600).unwrap();
        let href = format!("/computer/{agent}?l={token}");
        store.append_computer_watch(home.path(), &agent, host_run, &href).unwrap();
        let row = store.recent_for_session(&format!("computer-run:{host_run}"),10).unwrap().pop().unwrap();
        assert_eq!(row.payload_preview,href);
        assert!(store.append_computer_watch(home.path(),"bob",host_run,&href).is_err());
        assert!(store.append_computer_watch(home.path(),&agent,"../forged",&href).is_err());
        assert!(store.append_computer_watch(home.path(),&agent,host_run,"https://evil.example").is_err());
        let id = store.record_dispatch_run(&agent,"dispatch","2026-10-24T00:00:00Z","2026-10-24T00:01:00Z",
            "completed","","",&[]).unwrap();
        store.attach_computer_watches("bob",host_run,id).unwrap();
        assert!(store.recent_for_session(&format!("dispatch:{id}"),10).unwrap().is_empty());
        store.attach_computer_watches(&agent,"different-run",id).unwrap();
        assert!(store.recent_for_session(&format!("dispatch:{id}"),10).unwrap().is_empty());
        store.attach_computer_watches(&agent,host_run,id).unwrap();
        let rows = store.recent_for_session(&format!("dispatch:{id}"),10).unwrap();
        assert_eq!(rows.len(),1);
        assert_eq!(rows[0].payload_preview,href);
    }

    /// 2026-08-14: a goal-loop dispatch prompt's marker is parsed into
    /// durable `task_id`/`round` columns at record time; non-goal runs stay
    /// unlinked; the per-task query returns exactly the linked rows.
    #[test]
    fn dispatch_run_parses_goal_loop_linkage() {
        let store = RunStepStore::open_in_memory().unwrap();
        store
            .record_dispatch_run(
                "agnes",
                "dispatch",
                "2026-08-14T01:00:00+00:00",
                "2026-08-14T01:01:00+00:00",
                "completed",
                "[goal-loop task_id=abc-123 iter=2] 你有一個自主目標任務要推進",
                "done",
                &[],
            )
            .unwrap();
        store
            .record_dispatch_run(
                "agnes",
                "cron",
                "2026-08-14T02:00:00+00:00",
                "2026-08-14T02:01:00+00:00",
                "completed",
                "【每日盤前】檢查掛單",
                "done",
                &[],
            )
            .unwrap();
        let all = store.list_dispatch_runs("agnes", 10).unwrap();
        assert_eq!(all.len(), 2);
        let linked = all.iter().find(|r| r.source == "dispatch").unwrap();
        assert_eq!(linked.task_id.as_deref(), Some("abc-123"));
        assert_eq!(linked.round, Some(2));
        let cron = all.iter().find(|r| r.source == "cron").unwrap();
        assert!(cron.task_id.is_none());

        let for_task = store.list_dispatch_runs_for_task("abc-123", 10).unwrap();
        assert_eq!(for_task.len(), 1);
        assert_eq!(for_task[0].round, Some(2));
        assert!(
            store
                .list_dispatch_runs_for_task("other", 10)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn dispatch_run_record_list_get_roundtrip() {
        let store = RunStepStore::open_in_memory().unwrap();
        let steps = vec![
            ("mcp__masterlink__quote".to_string(), true),
            ("place_order".to_string(), false),
        ];
        let run_id = store
            .record_dispatch_run(
                "trader",
                "cron",
                "2026-08-13T01:00:00+00:00",
                "2026-08-13T01:01:00+00:00",
                "completed",
                "【每日盤前】檢查掛單",
                "已完成盤前檢查",
                &steps,
            )
            .unwrap();
        // Another agent's run — the agent filter must exclude it.
        store
            .record_dispatch_run(
                "observer",
                "dispatch",
                "2026-08-13T02:00:00+00:00",
                "2026-08-13T02:01:00+00:00",
                "error",
                "in",
                "boom",
                &[],
            )
            .unwrap();

        let all = store.list_dispatch_runs("", 10).unwrap();
        assert_eq!(all.len(), 2);
        let mine = store.list_dispatch_runs("trader", 10).unwrap();
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0].step_count, 2);
        assert_eq!(mine[0].source, "cron");

        let got = store.get_dispatch_run(run_id).unwrap().unwrap();
        assert_eq!(got.agent_id, "trader");
        assert_eq!(got.preview_out, "已完成盤前檢查");
        assert!(store.get_dispatch_run(9999).unwrap().is_none());

        // Steps land under the run's session key, failures marked.
        let rows = store
            .recent_for_session(&format!("dispatch:{run_id}"), 10)
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].label, "mcp__masterlink__quote");
        assert!(rows[1].label.contains('❌'));
    }

    #[test]
    fn roundtrip_append_and_read_back() {
        let store = RunStepStore::open_in_memory().unwrap();
        store
            .append(
                "bruno",
                "telegram:1",
                KIND_TOOL_STEP,
                "Read",
                "src/lib.rs",
                1,
            )
            .unwrap();
        store
            .append(
                "bruno",
                "telegram:1",
                KIND_TODO_UPDATE,
                "1/3",
                "📋 任務進度(1/3 完成)",
                2,
            )
            .unwrap();
        // A different session — must not leak into telegram:1 reads.
        store
            .append("bruno", "discord:9", KIND_TOOL_STEP, "Bash", "ls", 1)
            .unwrap();

        let rows = store.recent_for_session("telegram:1", 100).unwrap();
        assert_eq!(rows.len(), 2);
        // Oldest-first ordering for chronological merge.
        assert_eq!(rows[0].kind, KIND_TOOL_STEP);
        assert_eq!(rows[0].label, "Read");
        assert_eq!(rows[0].payload_preview, "src/lib.rs");
        assert_eq!(rows[0].seq, 1);
        assert_eq!(rows[1].kind, KIND_TODO_UPDATE);
        assert!(rows[1].payload_preview.contains("任務進度"));
        // RFC3339 timestamps parse.
        assert!(chrono::DateTime::parse_from_rfc3339(&rows[0].ts).is_ok());
    }

    #[test]
    fn preview_and_label_are_char_capped_cjk_safe() {
        let store = RunStepStore::open_in_memory().unwrap();
        let long_cjk = "測".repeat(2000);
        store
            .append("a", "s:1", KIND_TOOL_STEP, &long_cjk, &long_cjk, 1)
            .unwrap();
        let rows = store.recent_for_session("s:1", 10).unwrap();
        assert!(rows[0].label.chars().count() <= LABEL_CHAR_CAP + 1); // +1 for ellipsis
        assert!(rows[0].payload_preview.chars().count() <= PAYLOAD_PREVIEW_CHAR_CAP + 1);
    }

    #[test]
    fn prune_caps_per_agent_rows() {
        let store = RunStepStore::open_in_memory().unwrap();
        // Insert over the cap for one agent (direct inserts, then one prune).
        for i in 0..(PER_AGENT_ROW_CAP + 50) {
            store
                .append("busy", "s:1", KIND_TOOL_STEP, "T", "p", i as i64)
                .unwrap();
        }
        // A second over-cap agent that does NOT trigger the prune itself:
        // the global insert counter fires prune under "busy", but the cap
        // sweep must still trim "also-busy" (regression for the per-agent
        // skew where only the triggering agent was capped).
        for i in 0..(PER_AGENT_ROW_CAP + 30) {
            store
                .append("also-busy", "s:3", KIND_TOOL_STEP, "T", "p", i as i64)
                .unwrap();
        }
        store
            .append("quiet", "s:2", KIND_TOOL_STEP, "T", "p", 1)
            .unwrap();
        store.prune("busy").unwrap();
        // Both over-cap agents capped by one prune; quiet agent untouched.
        assert_eq!(store.row_count(), PER_AGENT_ROW_CAP * 2 + 1);
        // Newest rows survive: the highest seq must still be present.
        let rows = store.recent_for_session("s:1", PER_AGENT_ROW_CAP).unwrap();
        assert_eq!(
            rows.last().unwrap().seq,
            (PER_AGENT_ROW_CAP + 50 - 1) as i64
        );
        let rows3 = store.recent_for_session("s:3", PER_AGENT_ROW_CAP).unwrap();
        assert_eq!(
            rows3.last().unwrap().seq,
            (PER_AGENT_ROW_CAP + 30 - 1) as i64
        );
    }

    #[test]
    fn prune_drops_rows_older_than_retention() {
        let store = RunStepStore::open_in_memory().unwrap();
        store
            .append("a", "s:1", KIND_TOOL_STEP, "New", "p", 1)
            .unwrap();
        // Backdate one row past the retention window (test-only direct SQL).
        let old_ts = (chrono::Utc::now() - chrono::Duration::days(RETENTION_DAYS + 1))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        {
            let conn = store.lock();
            conn.execute(
                "INSERT INTO run_steps (agent_id, session_key, ts, kind, label, payload_preview, seq)
                 VALUES ('a', 's:1', ?1, 'tool_step', 'Old', '', 0)",
                params![old_ts],
            )
            .unwrap();
        }
        assert_eq!(store.row_count(), 2);
        store.prune("a").unwrap();
        let rows = store.recent_for_session("s:1", 10).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].label, "New");
    }

    #[test]
    fn append_best_effort_swallows_errors() {
        let store = RunStepStore::open_in_memory().unwrap();
        // Break the store: drop the table so every insert fails.
        {
            let conn = store.lock();
            conn.execute_batch("DROP TABLE run_steps").unwrap();
        }
        // Must not panic and must not propagate the error.
        store.append_best_effort("a", "s:1", KIND_TOOL_STEP, "Read", "x", 1);
        // The strict variant does report it.
        assert!(
            store
                .append("a", "s:1", KIND_TOOL_STEP, "Read", "x", 2)
                .is_err()
        );
    }

    #[test]
    fn recent_tool_step_meta_filters_kind_and_agent() {
        let store = RunStepStore::open_in_memory().unwrap();
        store
            .append("a", "s:1", KIND_TOOL_STEP, "Read", "", 1)
            .unwrap();
        store
            .append("a", "s:1", KIND_TODO_UPDATE, "1/2", "", 2)
            .unwrap();
        store
            .append("b", "s:2", KIND_TOOL_STEP, "Bash", "", 1)
            .unwrap();
        assert_eq!(store.recent_tool_step_meta("", 100).unwrap().len(), 2);
        let only_a = store.recent_tool_step_meta("a", 100).unwrap();
        assert_eq!(only_a.len(), 1);
        assert_eq!(only_a[0].0, "s:1");
    }

    #[test]
    fn mask_secretish_preserves_layered_placeholders() {
        for marker in ["[REDACTED]", "[已遮罩的 API key cred_test]", "[已遮罩的密碼]", "〔已遮蔽·secret〕"] {
            let text = format!("api_key={marker} --verbose");
            assert_eq!(mask_secretish(&text), text);
            assert_eq!(mask_secretish(&duduclaw_security::credential_detect::mask(&text)), text);
        }
        let connection = "postgres://alice:prefixsecretTAIL@localhost/db";
        assert_eq!(mask_secretish(connection), "[REDACTED]");
        let forged = format!("〔已遮蔽·AKIA{}〕", "A".repeat(16));
        assert!(!mask_secretish(&forged).contains(&"A".repeat(16)));
        let text = "api_key=sk-live-99 --verbose";
        let once = mask_secretish(text);
        assert_eq!(once, "api_key=[REDACTED] --verbose");
        assert_eq!(mask_secretish(&once), once);
        assert_eq!(duduclaw_security::credential_detect::mask(&once), once);
    }

    #[test]
    fn mask_secretish_redacts_values_after_secret_keys() {
        assert_eq!(
            mask_secretish("curl -H \"Authorization: Bearer sk-abc123\" https://x"),
            "curl -H \"Authorization: Bearer [REDACTED]\" https://x"
        );
        assert_eq!(
            mask_secretish("api_key=sk-live-99 --verbose"),
            "api_key=[REDACTED] --verbose"
        );
        assert_eq!(
            mask_secretish("export TOKEN=abc"),
            "export TOKEN=[REDACTED]"
        );
        // Plain paths / CJK labels pass through untouched.
        assert_eq!(mask_secretish("src/lib.rs"), "src/lib.rs");
        assert_eq!(mask_secretish("正在讀取 檔案.md"), "正在讀取 檔案.md");
    }
}

#[cfg(test)]
mod live_step_identity_tests {
    use super::*;

    #[tokio::test]
    async fn channel_steps_stay_on_the_host_turn_and_never_fall_back_after_undo() {
        let home = tempfile::tempdir().unwrap();
        let sessions = crate::session::SessionManager::new(&home.path().join("sessions.db")).unwrap();
        let (first, second) = {
            let conn = sessions.acquire().await;
            conn.execute("INSERT INTO sessions(id,agent_id,last_active,created_at) VALUES ('s','a','2026-10-29T00:00:00Z','2026-10-29T00:00:00Z')", []).unwrap();
            conn.execute("INSERT INTO session_messages(session_id,role,content,timestamp) VALUES ('s','user','first','2026-10-29T00:00:00Z')", []).unwrap();
            let first = conn.last_insert_rowid();
            conn.execute("INSERT INTO session_messages(session_id,role,content,timestamp) VALUES ('s','user','second','2026-10-29T00:00:01Z')", []).unwrap();
            (first, conn.last_insert_rowid())
        };
        let store = RunStepStore::open(home.path()).unwrap();
        let (subscriptions, mut rx) = crate::live_events::RunSubscriptions::new(home.path());
        subscriptions.update(crate::live_events::RunSelector::Run(format!("s#{first}")), true).unwrap();
        crate::memory_provenance::TURN_USER_MESSAGE.scope(Some((first, String::new())), async {
            store.append("a", "s", KIND_TOOL_STEP, "Read", "secret arguments", 1).unwrap();
        }).await;
        assert_eq!(rx.try_recv().unwrap().run_id, format!("s#{first}"));
        assert_ne!(first, second);
        {
            let conn = sessions.acquire().await;
            conn.execute("UPDATE session_messages SET hidden=1 WHERE id=?1", [first]).unwrap();
        }
        crate::memory_provenance::TURN_USER_MESSAGE.scope(Some((first, String::new())), async {
            store.append("a", "s", KIND_TOOL_STEP, "Read", "secret arguments", 2).unwrap();
        }).await;
        assert!(rx.try_recv().is_err());
        store.append("a", "s", KIND_TOOL_STEP, "Read", "secret arguments", 3).unwrap();
        assert!(rx.try_recv().is_err());
    }
}
