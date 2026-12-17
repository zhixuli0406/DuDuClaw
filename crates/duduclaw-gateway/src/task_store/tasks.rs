//! Task CRUD: listing, reading, inserting, updating and removing rows.
//! Moved verbatim out of `task_store.rs`.

use super::*;
use duduclaw_mcp_boundary::io_authority::verify_before_io;

/// Maximum extra metadata candidates inspected while filling a bounded list.
pub(crate) const TASK_LIST_SCAN_ALLOWANCE: usize = 500;

/// Fields of an occurrence task nobody may change through `update_task`.
pub(crate) const OCCURRENCE_FROZEN_FIELDS: [&str; 11] = [
    "assigned_to",
    "parent_task_id",
    "goal_mode",
    "acceptance_criteria",
    "acceptance_criteria_baseline",
    "tags",
    "title",
    "description",
    "depends_on",
    "deadline_at",
    "kind",
];

impl TaskStore {
    /// Bounded metadata read for untrusted dashboard invalidation hints.
    /// Never migrate a database or create an absent installation on this path.
    pub(crate) fn live_metadata(home: &Path, id: &str) -> Result<Option<(String, String)>, String> {
        if !duduclaw_core::is_valid_agent_id(id) { return Ok(None); }
        let conn = crate::review_evidence::audience::readonly_db(&home.join("tasks.db"))?;
        conn.query_row("SELECT assigned_to, status FROM tasks WHERE id=?1", params![id],
            |row| Ok((row.get(0)?, row.get(1)?)))
            .optional().map_err(|e| format!("read task event metadata: {e}"))
    }

    pub async fn list_tasks(
        &self,
        status: Option<&str>,
        agent_id: Option<&str>,
        priority: Option<&str>,
    ) -> Result<Vec<TaskRow>, String> {
        self.list_tasks_filtered(status, agent_id, priority, None)
            .await
    }

    /// `list_tasks` plus an optional `goal_mode` predicate, so goal-scoped
    /// consumers (the `/goals` dashboard page) don't pull the whole board
    /// over the wire just to keep a handful of rows.
    pub async fn list_tasks_filtered(
        &self,
        status: Option<&str>,
        agent_id: Option<&str>,
        priority: Option<&str>,
        goal_mode: Option<bool>,
    ) -> Result<Vec<TaskRow>, String> {
        self.list_tasks_filtered_inner(status, agent_id, priority, goal_mode, None, "", |_| true)
            .await.map(|(rows, _)| rows)
    }

    /// Stream metadata through the visibility gate before cutting the page.
    /// Only selected rows are materialized, newest-created first with a stable ID tie-break.
    /// Unlike the board view, pinned/updated rows do not outrank newer tasks.
    /// The predicate must only inspect in-memory assignee visibility. A2A
    /// ownership is checked in SQL; the boolean reports an exhausted scan cap.
    #[allow(clippy::too_many_arguments)]
    pub async fn list_tasks_filtered_bounded<F>(
        &self,
        status: Option<&str>,
        agent_id: Option<&str>,
        priority: Option<&str>,
        goal_mode: Option<bool>,
        limit: usize,
        principal: &str,
        visible: F,
    ) -> Result<(Vec<TaskRow>, bool), String>
    where F: FnMut(&str) -> bool + Send {
        if !(1..=1000).contains(&limit) {
            return Err("limit must be an integer between 1 and 1000".into());
        }
        self.list_tasks_filtered_inner(status, agent_id, priority, goal_mode, Some(limit), principal, visible).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn list_tasks_filtered_inner<F>(
        &self,
        status: Option<&str>,
        agent_id: Option<&str>,
        priority: Option<&str>,
        goal_mode: Option<bool>,
        limit: Option<usize>,
        principal: &str,
        mut visible: F,
    ) -> Result<(Vec<TaskRow>, bool), String>
    where F: FnMut(&str) -> bool + Send {
        let conn = self.conn.lock().await;
        // Metadata, owner checks and selected full rows share one read snapshot.
        let snapshot = conn.unchecked_transaction()
            .map_err(|e| format!("list snapshot: {e}"))?;
        let conn = &snapshot;
        let mut binds: Vec<String> = Vec::new();
        let columns = if limit.is_some() {
            let registry_exists: bool = conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'task_access_principals')",
                [], |r| r.get(0),
            ).map_err(|e| format!("list task access schema: {e}"))?;
            if !registry_exists || principal.is_empty() {
                return Err("task list access unavailable".into());
            }
            binds.push(principal.to_owned());
            "id, assigned_to, created_at"
        } else { TASK_COLUMNS };
        let mut sql = format!("SELECT {columns} FROM tasks WHERE 1=1");
        if let Some(s) = status {
            binds.push(s.to_string());
            sql.push_str(&format!(" AND status = ?{}", binds.len()));
        }
        if let Some(a) = agent_id {
            binds.push(a.to_string());
            sql.push_str(&format!(" AND assigned_to = ?{}", binds.len()));
        }
        if let Some(p) = priority {
            binds.push(p.to_string());
            sql.push_str(&format!(" AND priority = ?{}", binds.len()));
        }
        if let Some(g) = goal_mode {
            sql.push_str(if g {
                " AND goal_mode = 1"
            } else {
                " AND goal_mode = 0"
            });
        }
        // I-3b: archived tasks are hidden from every general listing by
        // default — the board, the heartbeat task-board pull, the goal-loop
        // driver's enumeration, autopilot rule scans, and digests all go
        // through this method (or `list_tasks`). Archiving is a deliberate
        // "take this out of active consideration" action, so once archived
        // a task should stop surfacing here the same way a `done` task
        // isn't re-dispatched. Every pre-existing row defaults to
        // archived=0 (migration DEFAULT), so this is behavior-neutral until
        // a caller actually archives something. Callers that need to browse
        // the archive explicitly use `list_tasks_paginated` instead.
        sql.push_str(" AND archived = 0");
        if let Some(limit) = limit {
            sql.push_str(&format!(" ORDER BY created_at DESC, id ASC LIMIT {}", limit + TASK_LIST_SCAN_ALLOWANCE));
            // Materialize the bounded metadata window before owner lookups,
            // including hidden owners in the budget. No full task is loaded.
            sql = format!("WITH candidates AS MATERIALIZED ({sql})
                SELECT id, assigned_to, NOT EXISTS (
                    SELECT 1 FROM task_access_principals p WHERE p.task_id = candidates.id
                    AND (typeof(p.principal) != 'text' OR p.principal = '' OR p.principal != ?1)
                ) FROM candidates ORDER BY created_at DESC, id ASC");
        } else {
            // Preserve the unlimited board view's pinned/updated ordering.
            sql.push_str(" ORDER BY pinned DESC, updated_at DESC");
        }

        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| format!("prepare list: {e}"))?;
        let params_ref: Vec<&dyn rusqlite::types::ToSql> = binds
            .iter()
            .map(|s| s as &dyn rusqlite::types::ToSql)
            .collect();
        if let Some(limit) = limit {
            let mut ids = Vec::with_capacity(limit);
            let scan_cap = limit + TASK_LIST_SCAN_ALLOWANCE;
            let mut scanned = 0;
            {
                let mut candidates = stmt.query(params_ref.as_slice())
                    .map_err(|e| format!("query list metadata: {e}"))?;
                // Test the bound before advancing SQLite: do not read one extra row.
                while ids.len() < limit && scanned < scan_cap {
                    let Some(row) = candidates.next()
                        .map_err(|e| format!("read list metadata: {e}"))? else { break; };
                    let id: String = row.get(0).map_err(|e| format!("read task id: {e}"))?;
                    let assignee: String = row.get(1).map_err(|e| format!("read task assignee: {e}"))?;
                    let owner_allows: bool = row.get(2).map_err(|e| format!("read task owner visibility: {e}"))?;
                    scanned += 1;
                    if visible(&assignee) && owner_allows {
                        ids.push(id);
                    }
                }
            }
            let mut selected = conn.prepare(&format!("SELECT {TASK_COLUMNS} FROM tasks WHERE id = ?1"))
                .map_err(|e| format!("prepare selected tasks: {e}"))?;
            let rows = ids.iter().map(|id| selected.query_row(params![id], row_to_task)
                .map_err(|e| format!("read selected task: {e}"))).collect::<Result<Vec<_>, _>>()?;
            return Ok((rows, scanned == scan_cap));
        }
        let rows = stmt
            .query_map(params_ref.as_slice(), row_to_task)
            .map_err(|e| format!("query list: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("collect list: {e}"))?;
        Ok((rows, false))
    }

    /// I-3b: paginated task listing with a total count, for board views that
    /// need to page through more rows than a client-side slice can safely
    /// hold — the prior `/goals` UI hard-cut finished tasks at 20 with no
    /// way to see the rest (`web/src/pages/GoalsPage.tsx` `.slice(0, 20)`).
    /// Same filter set as [`Self::list_tasks_filtered`], plus an explicit
    /// `archived` tri-state so a caller can deliberately browse the
    /// archive instead of always excluding it: `None` or `Some(false)` ⇒
    /// non-archived only (same default as `list_tasks_filtered`),
    /// `Some(true)` ⇒ archived rows only. `limit` is clamped to `[1, 200]`
    /// so a malformed page size can't force an unbounded scan; `offset` is
    /// floored at 0. Ordering matches `list_tasks_filtered`: pinned rows
    /// first, then most-recently-updated.
    pub async fn list_tasks_paginated(
        &self,
        status: Option<&str>,
        agent_id: Option<&str>,
        priority: Option<&str>,
        goal_mode: Option<bool>,
        archived: Option<bool>,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<TaskRow>, i64), String> {
        self.list_tasks_page_for_principal(status, agent_id, priority, goal_mode, archived, limit, offset, None).await
    }

    /// Dashboard pagination applies the owner restriction before LIMIT and COUNT.
    /// (v1.81 P1c: the query lives in `personal_hiding.rs`, which can also
    /// exclude hidden Personal employees; none are excluded here.)
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn list_tasks_page_for_principal(
        &self, status: Option<&str>, agent_id: Option<&str>, priority: Option<&str>,
        goal_mode: Option<bool>, archived: Option<bool>, limit: i64, offset: i64,
        principal: Option<&str>,
    ) -> Result<(Vec<TaskRow>, i64), String> {
        self.list_tasks_page_hiding(status, agent_id, priority, goal_mode, archived, limit, offset, principal,
            &std::collections::BTreeSet::new()).await
    }

    pub async fn get_task(&self, id: &str) -> Result<Option<TaskRow>, String> {
        let conn = self.conn.lock().await;
        conn.query_row(
            &format!("SELECT {TASK_COLUMNS} FROM tasks WHERE id = ?1"),
            params![id],
            row_to_task,
        )
        .optional()
        .map_err(|e| format!("get task: {e}"))
    }

    pub async fn insert_task(&self, row: &TaskRow) -> Result<(), String> {
        let mut connection = self.conn.lock().await;
        let conn = begin_live_write(&mut connection)?;
        insert_task_tx(&conn, row)?;
        commit_live_write(conn)
    }

    pub(crate) async fn insert_routed_goal_tasks(
        &self, rows: &[TaskRow], status: &crate::channel_routes::TurnStatus,
    ) -> Result<(), String> {
        use crate::channel_routes::LiveTransportCheck;

        if !status.valid().await {
            return Err("channel goal authority changed before task creation".into());
        }
        let mut connection = self.conn.lock().await;
        // Match the task store's transaction-first admission order. Staged
        // rows roll back if the route, isolation or conversation fence fails.
        let tx = begin_live_write(&mut connection)?;
        for row in rows {
            insert_task_tx(&tx, row)?;
        }
        status.commit_discord_goal(|| commit_live_write(tx))
    }

    /// Freeze this task's team spec, **once**.
    ///
    /// Returns `true` when this call is the one that wrote it, `false` when a
    /// spec was already frozen (the stored one always wins). The `WHERE
    /// team_spec_json IS NULL` guard is what makes "freeze once" a property of
    /// the store rather than a convention two call sites have to remember —
    /// `acceptance_criteria_baseline` relies on having exactly two writers, and
    /// this column has more (goal creation plus the goal loop's
    /// pre-first-round backfill for tasks born on the chat / autopilot /
    /// intent / plan-first paths).
    ///
    /// There is deliberately **no** setter that overwrites an existing value.
    pub async fn freeze_team_spec(&self, id: &str, spec_json: &str) -> Result<bool, String> {
        require_safe_contract(spec_json)?;
        let mut connection = self.conn.lock().await;
        let conn = begin_live_write(&mut connection)?;
        verify_before_io().map_err(|e| e.to_string())?;
        let n = conn
            .execute(
                "UPDATE tasks SET team_spec_json = ?2, updated_at = ?3
                  WHERE id = ?1 AND team_spec_json IS NULL",
                params![id, spec_json, Utc::now().to_rfc3339()],
            )
            .map_err(|e| format!("freeze team spec: {e}"))?;
        commit_live_write(conn)?;
        Ok(n == 1)
    }

    /// The raw frozen team spec JSON for a task, if any. `Ok(None)` covers
    /// both "no such task" and "this task has no team" — callers treat them
    /// identically (Solo), so distinguishing them here would buy nothing.
    pub async fn team_spec_json(&self, id: &str) -> Result<Option<String>, String> {
        let conn = self.conn.lock().await;
        conn.query_row(
            "SELECT team_spec_json FROM tasks WHERE id = ?1",
            params![id],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()
        .map(|outer| outer.flatten())
        .map_err(|e| format!("read team spec: {e}"))
    }

    /// RFC-26 §4.5 (P6.5): atomically claim an unassigned task. Compare-and-set on
    /// `assigned_to` — only succeeds if the task is currently unassigned (`''`).
    /// Returns `true` if this caller won the claim, `false` if already assigned.
    pub async fn claim_task(&self, id: &str, agent_id: &str, now: &str) -> Result<bool, String> {
        let mut connection = self.conn.lock().await;
        let conn = begin_live_write(&mut connection)?;
        verify_before_io().map_err(|e| e.to_string())?;
        let n = conn
            .execute(
                "UPDATE tasks SET assigned_to=?2, updated_at=?3 WHERE id=?1 AND assigned_to='' AND kind IN ('task','goal')",
                params![id, agent_id, now],
            )
            .map_err(|e| format!("claim task: {e}"))?;
        commit_live_write(conn)?;
        Ok(n > 0)
    }

    /// WP4 hand-off: reassign every *open* (not-`done`) task owned by
    /// `from_agent` to `to_agent`, and follow through on any active claim/lease
    /// so the successor holds the work outright. Returns the number of tasks
    /// moved. Idempotent — a re-run finds nothing left assigned to `from_agent`.
    /// Discovery rows are excluded: their run ledger is bound to the original
    /// agent, and reassigning them breaks attribution for every public view.
    /// Runs of a continuous responsibility are left with their owner (M-1,
    /// E-M5): a hand-off moves the employee's ordinary work only; the
    /// responsibility itself is changed through its own controls.
    pub async fn reassign_open_tasks(
        &self,
        from_agent: &str,
        to_agent: &str,
        now: &str,
    ) -> Result<u64, String> {
        let mut connection = self.conn.lock().await;
        let conn = begin_live_write(&mut connection)?;
        verify_before_io().map_err(|e| e.to_string())?;
        let n = conn
            .execute(
                "UPDATE tasks
                    SET assigned_to = ?2,
                        claimed_by = CASE WHEN claimed_by = ?1 THEN ?2 ELSE claimed_by END,
                        updated_at = ?3
                  WHERE assigned_to = ?1 AND status != 'done' AND kind IN ('task','goal')
                    AND NOT EXISTS (SELECT 1 FROM responsibility_occurrences o
                                     WHERE o.task_id = tasks.id)",
                params![from_agent, to_agent, now],
            )
            .map_err(|e| format!("reassign open tasks: {e}"))?;
        commit_live_write(conn)?;
        Ok(n as u64)
    }

    /// All `(task_id, parent_task_id)` edges — for cycle detection.
    pub async fn parent_edges(&self) -> Result<Vec<(String, Option<String>)>, String> {
        let conn = self.conn.lock().await;
        let mut stmt = conn
            .prepare("SELECT id, parent_task_id FROM tasks")
            .map_err(|e| format!("prepare edges: {e}"))?;
        let rows = stmt
            .query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
            })
            .map_err(|e| format!("query edges: {e}"))?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| format!("collect edges: {e}"))?;
        Ok(rows)
    }

    /// RFC-26 §4.5: would setting `child.parent = new_parent` create a cycle?
    pub async fn would_create_parent_cycle(
        &self,
        child: &str,
        new_parent: &str,
    ) -> Result<bool, String> {
        let edges = self.parent_edges().await?;
        Ok(introduces_parent_cycle(&edges, child, new_parent))
    }

    pub async fn update_task(
        &self,
        id: &str,
        fields: &serde_json::Value,
    ) -> Result<Option<TaskRow>, String> {
        self.update_task_with_cost_policy(id, fields, None).await
    }

    /// Employee writes can narrow a ceiling, checked under the same write lock.
    /// `Some(default)` refuses widening the current explicit/default ceiling.
    pub async fn update_task_with_cost_policy(
        &self,
        id: &str,
        fields: &serde_json::Value,
        employee_default_cap: Option<u64>,
    ) -> Result<Option<TaskRow>, String> {
        // These creation-time fields are not part of the update whitelist.
        // Refuse them explicitly: silently dropping a reparent request would
        // report success without ever exercising the A2A SQL owner guard.
        if fields.get("parent_task_id").is_some() || fields.get("a2a_owner").is_some() {
            return Err("parent_task_id and a2a_owner cannot be updated".into());
        }
        let cost_cap_cents = crate::goal_create_core::parse_cost_cap_cents(fields)?;
        // depends_on rewires the dependency graph — gate it fail-closed at the
        // store boundary: must be a JSON array of ids, no self-dependency, and
        // must not close a cycle (visited-set walk over the current edges).
        // Shape validation is pure; the cycle check runs INSIDE the write
        // transaction below so check and write cannot be raced apart (TOCTOU).
        let new_deps: Option<Vec<String>> = match fields.get("depends_on") {
            Some(deps_val) => {
                let Some(deps_json) = deps_val.as_str() else {
                    return Err("depends_on must be a JSON-array string of task ids".into());
                };
                let Ok(deps) = serde_json::from_str::<Vec<String>>(deps_json) else {
                    return Err("depends_on must be a JSON-array string of task ids".into());
                };
                Some(deps)
            }
            None => None,
        };
        // Scoped block ensures all non-Send refs are dropped before the next await.
        {
            let mut conn = self.conn.lock().await;
            verify_before_io().map_err(|e| e.to_string())?;
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| format!("update task: begin: {e}"))?;
            let kind: Option<String> = tx
                .query_row("SELECT kind FROM tasks WHERE id=?1", params![id], |r| {
                    r.get(0)
                })
                .optional()
                .map_err(|e| e.to_string())?;
            if kind.as_deref() == Some("discovery") {
                return Err("discovery tasks require the dedicated lifecycle service".into());
            }
            // P2-A E-M5: an occurrence of a responsibility is run by the
            // system — nobody reassigns it or rewrites its control fields
            // (status and progress writes stay allowed).
            if OCCURRENCE_FROZEN_FIELDS.iter().any(|k| fields.get(*k).is_some()) {
                let is_occurrence: bool = tx
                    .query_row(
                        "SELECT EXISTS (SELECT 1 FROM responsibility_occurrences WHERE task_id = ?1)",
                        params![id],
                        |r| r.get(0),
                    )
                    .map_err(|e| format!("update task: occurrence check: {e}"))?;
                if is_occurrence {
                    return Err(format!(
                        "task {id} is a run of a continuous responsibility; its assignee and \
                         control fields are managed by the system"
                    ));
                }
            }
            // P2-A C7: a task an operator stopped stays stopped — no status
            // write (dashboard `tasks.update` or MCP `tasks_update`) may move
            // it out of `cancelled`. Only tasks with a stop request are
            // affected; every other task is unchanged.
            if fields.get("status").is_some() {
                let stopped: bool = tx
                    .query_row(&format!("SELECT {}", in_stop_tree_sql("?1")), params![id], |r| {
                        r.get(0)
                    })
                    .map_err(|e| format!("update task: stop check: {e}"))?;
                if stopped {
                    return Err(format!(
                        "task {id} was stopped by an operator; its status cannot be changed"
                    ));
                }
            }
            if let Some(deps) = &new_deps {
                let edges = depends_edges_conn(&tx)?;
                if introduces_dependency_cycle(&edges, id, deps) {
                    return Err(format!(
                        "dependency cycle rejected: task {id} would (transitively) depend on itself"
                    ));
                }
            }
            if cost_cap_cents.is_some() {
                let (goal_mode, old_cap): (bool, Option<u64>) = tx
                    .query_row(
                        "SELECT goal_mode, cost_cap_cents FROM tasks WHERE id=?1",
                        params![id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .map_err(|e| format!("update task: goal check: {e}"))?;
                if let Some(default_cap) = employee_default_cap {
                    let ceiling = old_cap.unwrap_or(default_cap);
                    if ceiling > 0 && cost_cap_cents.is_some_and(|cap| cap > ceiling) {
                        return Err("only an operator can raise a goal cost ceiling".into());
                    }
                }
                if !goal_mode {
                    return Err("cost_cap_cents is only supported for goals".into());
                }
            }
            let now = Utc::now().to_rfc3339();
            let mut sets = vec!["updated_at = ?1".to_string()];
            let mut binds: Vec<String> = vec![now];

            macro_rules! opt_field {
                ($key:expr, $col:expr) => {
                    if let Some(v) = fields.get($key).and_then(|v| v.as_str()) {
                        binds.push(if matches!($key, "title" | "description" | "blocked_reason" | "acceptance_criteria") {
                            mask_derived_text(v)
                        } else { v.to_string() });
                        sets.push(format!("{} = ?{}", $col, binds.len()));
                    }
                };
            }
            if let Some(cap) = cost_cap_cents {
                binds.push(cap.to_string());
                sets.push(format!("cost_cap_cents = ?{}", binds.len()));
            }
            opt_field!("title", "title");
            opt_field!("description", "description");
            opt_field!("status", "status");
            opt_field!("priority", "priority");
            opt_field!("assigned_to", "assigned_to");
            opt_field!("blocked_reason", "blocked_reason");
            opt_field!("depends_on", "depends_on");
            // H9-G goal contract freeze: the mutable acceptance_criteria copy
            // is updatable here (store layer is identity-agnostic, matching
            // every other field above) — authorization lives at the caller
            // boundary. The dashboard RPC path (`handlers.rs::handle_tasks_update`)
            // is Operator-ACL-gated and forwards this field through. The
            // agent-facing MCP path (`mcp.rs::handle_tasks_update`) explicitly
            // refuses to forward this field for `goal_mode` tasks before
            // reaching this function, so an agent identity can never exercise
            // this branch on a frozen goal contract. `acceptance_criteria_baseline`
            // deliberately has NO opt_field entry — no code path updates it
            // after `insert_task`.
            opt_field!("acceptance_criteria", "acceptance_criteria");
            if let Some(v) = fields.get("tags").and_then(|v| v.as_str()) {
                binds.push(mask_derived_text(v));
                sets.push(format!("tags = ?{}", binds.len()));
            }
            // I-3b task list operations: archived/pinned are booleans, not
            // strings, so they bypass the `opt_field!` macro (which only
            // reads `.as_str()`) — same shape as the `tags` special-case
            // above. `handlers.rs::handle_tasks_archive/unarchive/pin/unpin`
            // are thin wrappers that funnel through this generic update path
            // (same pattern as the existing `tasks.assign` → `handle_tasks_update`
            // delegation), so the HS4 agent-binding ACL check above already
            // covers these writes — no separate authorization branch needed.
            if let Some(v) = fields.get("archived").and_then(|v| v.as_bool()) {
                binds.push((v as i64).to_string());
                sets.push(format!("archived = ?{}", binds.len()));
            }
            if let Some(v) = fields.get("pinned").and_then(|v| v.as_bool()) {
                binds.push((v as i64).to_string());
                sets.push(format!("pinned = ?{}", binds.len()));
            }

            // Auto-set completed_at when status changes to done
            if fields.get("status").and_then(|v| v.as_str()) == Some("done") {
                binds.push(Utc::now().to_rfc3339());
                sets.push(format!("completed_at = ?{}", binds.len()));
            }

            binds.push(id.to_string());
            let sql = format!(
                "UPDATE tasks SET {} WHERE id = ?{}",
                sets.join(", "),
                binds.len()
            );

            let params_ref: Vec<&dyn rusqlite::types::ToSql> = binds
                .iter()
                .map(|s| s as &dyn rusqlite::types::ToSql)
                .collect();
            verify_before_io().map_err(|e| e.to_string())?;
            tx.execute(&sql, params_ref.as_slice())
                .map_err(|e| format!("update task: {e}"))?;
            verify_before_io().map_err(|e| e.to_string())?;
            tx.commit()
                .map_err(|e| format!("update task: commit: {e}"))?;
        }

        self.get_task(id).await
    }

    /// A1 (StateAct): persist the self-reported `pending_hypotheses`
    /// snapshot for a goal-mode task so the next dispatch's `<state>` block
    /// carries it forward. `None` clears the column. Deliberately a small
    /// direct UPDATE rather than routing through [`Self::update_task`]'s
    /// generic field whitelist — keeps this narrow, best-effort write path
    /// isolated from that method's cycle-checking / dependency-rewrite
    /// logic, which has nothing to do with this column.
    pub async fn set_goal_state_json(
        &self,
        id: &str,
        state_json: Option<&str>,
    ) -> Result<(), String> {
        let mut connection = self.conn.lock().await;
        let conn = begin_live_write(&mut connection)?;
        verify_before_io().map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE tasks SET goal_state_json = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, state_json.map(mask_derived_text), Utc::now().to_rfc3339()],
        )
        .map_err(|e| format!("set goal_state_json: {e}"))?;
        commit_live_write(conn)?;
        Ok(())
    }

    /// M7: read-merge-write update of `tasks.goal_state_json`, holding the
    /// store's single connection `Mutex` across the whole read→mutate→write
    /// sequence so two concurrent callers merging DIFFERENT keys into the
    /// same task's snapshot cannot lose either other's write.
    ///
    /// The bug this fixes: `goal_state_json` is a single JSON blob shared by
    /// multiple independent writers (`goal_loop.rs::capture_round_state`
    /// writes `pending_hypotheses`; `dispatch_engine.rs`'s acceptance review
    /// writes `confirmed_facts` — see [`Self::set_goal_state_json`]'s
    /// callers). A writer that does read-then-`set_goal_state_json`-the-whole-blob
    /// outside any lock can race another writer touching a DIFFERENT field:
    /// whichever `UPDATE` lands second wins with a value it computed from a
    /// stale read, silently discarding the other writer's field. Holding this
    /// crate's single `conn` mutex across the read AND the write closes that
    /// window for any two callers that both go through this method.
    ///
    /// `f` receives a mutable `serde_json::Value` — guaranteed to be a JSON
    /// object — to edit in place; whatever it leaves behind is persisted.
    /// Missing / malformed / non-object stored JSON degrades to an empty
    /// `{}` object first (same "never fabricate, just start from nothing"
    /// contract [`crate::goal_state::GoalStateSnapshot::from_json`] uses)
    /// rather than failing the merge.
    ///
    /// Both writers go through this API: `capture_round_state`
    /// (`pending_hypotheses`) and `DispatchEngine::persist_confirmed_facts`
    /// (`confirmed_facts`) — each merge must touch only its own key so
    /// concurrent merges from the two drivers cannot clobber each other.
    pub async fn merge_goal_state_json(
        &self,
        id: &str,
        f: impl FnOnce(&mut serde_json::Value),
    ) -> Result<(), String> {
        let mut connection = self.conn.lock().await;
        let conn = begin_live_write(&mut connection)?;
        let current: Option<String> = conn
            .query_row(
                "SELECT goal_state_json FROM tasks WHERE id = ?1",
                params![id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()
            .map_err(|e| format!("merge_goal_state_json read: {e}"))?
            .flatten();
        let mut value: serde_json::Value = current
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_else(|| serde_json::json!({}));
        if !value.is_object() {
            value = serde_json::json!({});
        }
        f(&mut value);
        duduclaw_security::credential_detect::mask_json(&mut value);
        let new_json = serde_json::to_string(&value)
            .map_err(|e| format!("merge_goal_state_json serialize: {e}"))?;
        verify_before_io().map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE tasks SET goal_state_json = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, new_json, Utc::now().to_rfc3339()],
        )
        .map_err(|e| format!("merge_goal_state_json write: {e}"))?;
        commit_live_write(conn)?;
        Ok(())
    }

    /// Generic delete. Discovery rows own a run ledger, frozen request,
    /// artifacts and possibly a pending approval, so they are refused here
    /// (same rule as [`Self::update_task`]); the kind check and the delete are
    /// one statement, so no concurrent writer can slip a discovery row through.
    pub async fn remove_task(&self, id: &str) -> Result<bool, String> {
        let mut connection = self.conn.lock().await;
        let conn = begin_live_write(&mut connection)?;
        verify_before_io().map_err(|e| e.to_string())?;
        let count = conn
            .execute(
                "DELETE FROM tasks WHERE id = ?1 AND kind <> 'discovery'",
                params![id],
            )
            .map_err(|e| format!("remove task: {e}"))?;
        if count == 0 {
            let kind: Option<String> = conn
                .query_row("SELECT kind FROM tasks WHERE id = ?1", params![id], |r| {
                    r.get(0)
                })
                .optional()
                .map_err(|e| format!("remove task: {e}"))?;
            if kind.is_some() {
                return Err("discovery tasks require the dedicated lifecycle service".into());
            }
        }
        commit_live_write(conn)?;
        Ok(count > 0)
    }

    // ── G1 durable dispatch ─────────────────────────────────
    //
    // Migration direction: cross-agent delegation is moving off the legacy
    // file IPC (`bus_queue.jsonl`, consumed by `dispatcher.rs`) onto this
    // durable SQLite lifecycle. The file rail stays as a compatibility path
    // (see `dispatch_engine.rs` header); NEW durable work goes through these
    // methods: `pending` → atomic claim → `in_progress` (leased) →
    // `done` / `review` (goal mode) / `failed` / `needs_human`.
}

pub(crate) fn row_to_task(row: &rusqlite::Row) -> rusqlite::Result<TaskRow> {
    Ok(TaskRow {
        id: row.get(0)?,
        title: row.get(1)?,
        description: row.get(2)?,
        status: row.get(3)?,
        priority: row.get(4)?,
        assigned_to: row.get(5)?,
        created_by: row.get(6)?,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
        completed_at: row.get(9)?,
        blocked_reason: row.get(10)?,
        parent_task_id: row.get(11)?,
        tags: row.get(12)?,
        message_id: row.get(13)?,
        claimed_by: row.get(14)?,
        claimed_at: row.get(15)?,
        lease_expires_at: row.get(16)?,
        depends_on: row.get(17)?,
        retry_count: row.get(18)?,
        max_retries: row.get(19)?,
        goal_mode: row.get::<_, i64>(20)? != 0,
        acceptance_criteria: row.get(21)?,
        result_summary: row.get(22)?,
        judge_feedback: row.get(23)?,
        goal_id: row.get(24)?,
        lease_renewed_at: row.get(25)?,
        source_channel: row.get(26)?,
        source_chat_id: row.get(27)?,
        revision_round: row.get(28)?,
        diminishing: row.get::<_, i64>(29)? != 0,
        agent_seconds: row.get(30)?,
        goal_state_json: row.get(31)?,
        source_discord_guild_id: row.get(32)?,
        deadline_at: row.get(33)?,
        risk_boundary: row.get(34)?,
        acceptance_criteria_baseline: row.get(35)?,
        pause_reason: row.get(36)?,
        plan_pending: row.get(37)?,
        plan_review: row.get(51)?,
        a2a_owner: row.get(52)?,
        archived: row.get::<_, i64>(38)? != 0,
        pinned: row.get::<_, i64>(39)? != 0,
        team_spec_json: row.get(40)?,
        kind: match row.get::<_, String>(41)?.as_str() {
            "task" => TaskKind::Task,
            "goal" => TaskKind::Goal,
            "discovery" => TaskKind::Discovery,
            value => {
                return Err(rusqlite::Error::FromSqlConversionFailure(
                    41,
                    rusqlite::types::Type::Text,
                    Box::new(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("unknown task kind: {value}"),
                    )),
                ));
            }
        },
        discovery_spec_json: row.get(42)?,
        discovery_run_id: row.get(43)?,
        discovery_approval_id: row.get(44)?,
        criteria_ledger: row.get(45)?,
        authority_revision: row.get(46)?,
        on_behalf_of: row.get(47)?,
        created_via: row.get(48)?,
        cost_cap_cents: row.get(49)?,
        timeout_secs: row.get(50)?,
        source_origin_proof: row.get(53)?,
        pending_question_json: row.get(54)?,
    })
}

/// The `insert_task` SQL on a caller-held connection or transaction, shared
/// with `materialize_occurrence` so an occurrence task is inserted in the same
/// transaction as its link and its consumed wake fact.
///
/// P2-A C7: a task whose `parent_task_id` lies inside a stop request's tree is
/// refused — an employee cannot open new sub-tasks under a stopped run.
pub(super) fn insert_task_tx(conn: &Connection, row: &TaskRow) -> Result<(), String> {
    // F6h writer gate (protected mode only): no task for a tombstoned label.
    crate::isolation_label_stores::check_label_writable_at(conn, &row.assigned_to)?;
    for contract in [&row.team_spec_json, &row.discovery_spec_json, &row.criteria_ledger,
        &row.acceptance_criteria_baseline].into_iter().flatten()
    {
        require_safe_contract(contract)?;
    }
    if row
        .cost_cap_cents
        .is_some_and(|cap| cap == 0 || cap > i64::MAX as u64)
    {
        return Err("cost_cap_cents must be a positive integer <= 9223372036854775807".into());
    }
    if row.cost_cap_cents.is_some() && !row.goal_mode {
        return Err("cost_cap_cents is only supported for goals".into());
    }
    crate::goal_create_core::check_timeout_secs(row.timeout_secs)?;
    if row.timeout_secs.is_some() && !row.goal_mode {
        return Err("timeout_secs is only supported for goals".into());
    }
    if row.kind == TaskKind::Discovery
        && (row.goal_mode || row.discovery_run_id.is_none() || row.discovery_spec_json.is_none())
    {
        return Err("discovery requires a frozen specification and dedicated run identity".into());
    }
    if let Some(parent) = row.parent_task_id.as_deref() {
        let stopped: bool = conn
            .query_row(&format!("SELECT {}", in_stop_tree_sql("?1")), params![parent], |r| {
                r.get(0)
            })
            .map_err(|e| format!("insert task: stop check: {e}"))?;
        if stopped {
            return Err(format!(
                "parent task {parent} was stopped by an operator; new sub-tasks are refused"
            ));
        }
        // L-5: the stop check walks STOP_ANCESTRY_DEPTH levels up; a chain
        // deeper than that would hide its root's stop, so it is not built.
        let depth: i64 = conn
            .query_row(
                &format!(
                    "WITH RECURSIVE anc(id, depth) AS ( \
                       SELECT ?1, 1 UNION ALL SELECT t.parent_task_id, anc.depth + 1 FROM tasks t \
                       JOIN anc ON t.id = anc.id WHERE t.parent_task_id IS NOT NULL \
                         AND anc.depth <= {STOP_ANCESTRY_DEPTH}) SELECT MAX(depth) FROM anc"
                ),
                params![parent],
                |r| r.get(0),
            )
            .map_err(|e| format!("insert task: depth check: {e}"))?;
        if depth >= STOP_ANCESTRY_DEPTH as i64 {
            return Err(format!(
                "parent task {parent} is already {depth} levels deep; deeper sub-tasks are refused"
            ));
        }
    }
    let kind = if row.kind == TaskKind::Task && row.goal_mode {
        TaskKind::Goal
    } else {
        row.kind
    };
    verify_before_io().map_err(|e| e.to_string())?;
    conn.execute(
        "INSERT INTO tasks
            (id, title, description, status, priority, assigned_to, created_by,
             created_at, updated_at, completed_at, blocked_reason,
             parent_task_id, tags, message_id,
             claimed_by, claimed_at, lease_expires_at, depends_on, retry_count,
             max_retries, goal_mode, acceptance_criteria, result_summary, judge_feedback,
             goal_id, lease_renewed_at, source_channel, source_chat_id,
             revision_round, diminishing, agent_seconds, source_discord_guild_id,
             deadline_at, risk_boundary, acceptance_criteria_baseline, pause_reason,
             plan_pending, archived, pinned, team_spec_json, kind, discovery_spec_json, discovery_run_id, discovery_approval_id, criteria_ledger, authority_revision,
             on_behalf_of, created_via, cost_cap_cents, timeout_secs, plan_review, a2a_owner,
             source_origin_proof)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                 ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28,
                 ?29, ?30, ?31, ?32, ?33, ?34, ?35, ?36, ?37, ?38, ?39, ?40, ?41, ?42, ?43, ?44, ?45, ?46,
                 ?47, ?48, ?49, ?50, ?51, ?52, ?53)",
        params![
            row.id,
            mask_derived_text(&row.title),
            mask_derived_text(&row.description),
            row.status,
            row.priority,
            row.assigned_to,
            row.created_by,
            row.created_at,
            row.updated_at,
            row.completed_at,
            row.blocked_reason.as_deref().map(mask_derived_text),
            row.parent_task_id,
            mask_derived_text(&row.tags),
            row.message_id,
            row.claimed_by,
            row.claimed_at,
            row.lease_expires_at,
            row.depends_on,
            row.retry_count,
            row.max_retries,
            row.goal_mode as i64,
            row.acceptance_criteria.as_deref().map(mask_derived_text),
            row.result_summary.as_deref().map(mask_derived_text),
            row.judge_feedback.as_deref().map(mask_derived_text),
            row.goal_id,
            row.lease_renewed_at,
            row.source_channel,
            row.source_chat_id,
            row.revision_round,
            row.diminishing as i64,
            row.agent_seconds,
            row.source_discord_guild_id,
            row.deadline_at,
            row.risk_boundary.as_deref().map(mask_derived_text),
            row.acceptance_criteria_baseline,
            row.pause_reason.as_deref().map(mask_derived_text),
            row.plan_pending.as_deref().map(mask_derived_text),
            row.archived as i64,
            row.pinned as i64,
            row.team_spec_json,
            kind.as_str(),
            row.discovery_spec_json,
            row.discovery_run_id,
            row.discovery_approval_id,
            row.criteria_ledger,
            row.authority_revision,
            row.on_behalf_of,
            row.created_via,
            row.cost_cap_cents,
            row.timeout_secs,
            row.plan_review.as_deref().map(mask_derived_text),
            row.a2a_owner,
            // A proof only ever accompanies the source conversation it covers.
            row.source_chat_id.as_ref().and(row.source_origin_proof.as_ref()),
        ],
    )
    .map_err(|e| format!("insert task: {e}"))?;
    // Correlation comes from the gateway execution context, never TaskRow input.
    if row.source_channel.as_deref() == Some("webchat") {
        if let Some((session, turn)) = crate::approval::current_origin()? {
            if row.source_chat_id.as_deref() == Some(session.as_str()) {
                conn.execute("UPDATE tasks SET source_turn_id=?2 WHERE id=?1", params![row.id, turn])
                    .map_err(|e| format!("record task turn: {e}"))?;
            }
        }
    }
    Ok(())
}

impl TaskStore {
    /// Bounded host-stamped WebChat origins; legacy rows without a turn stay unlinked.
    pub(crate) async fn cards_for_session(&self, session: &str) -> Result<Vec<(Option<String>, TaskRow)>, String> {
        let conn = self.conn.lock().await;
        let mut stmt = conn.prepare(
            "SELECT source_turn_id, id FROM tasks WHERE source_channel='webchat'
             AND source_chat_id=?1 ORDER BY created_at DESC, id DESC LIMIT 100"
        ).map_err(|e| format!("prepare session tasks: {e}"))?;
        // Keep row_to_task's canonical offsets by reading the turn separately.
        let ids = stmt.query_map([session], |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| format!("query session tasks: {e}"))?
            .collect::<Result<Vec<_>, _>>().map_err(|e| format!("read session tasks: {e}"))?;
        let mut out = Vec::new();
        for (turn, id) in ids {
            let row = conn.query_row(&format!("SELECT {TASK_COLUMNS} FROM tasks WHERE id=?1"), [id], row_to_task)
                .map_err(|e| format!("read session task: {e}"))?;
            out.push((turn, row));
        }
        Ok(out)
    }
}
