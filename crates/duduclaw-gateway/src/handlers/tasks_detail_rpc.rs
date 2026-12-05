//! Split out of the pre-split `handlers.rs` (P12b). Pure movement.

#[allow(unused_imports)]
use super::*;

impl MethodHandler {
    // ── Task comment handlers (L2) ──────────────────────────

    /// Maximum comment length (characters). Long enough for a substantive note,
    /// bounded so a single comment can't bloat the store / timeline.
    pub(crate) const MAX_COMMENT_CHARS: usize = 4000;

    /// Resolve the agent that owns `task_id` and confirm the caller may access
    /// it at `level`. Fail-closed: an unknown task denies for non-admins (an
    /// admin gets a plain "not found"). Returns the loaded `TaskRow` on success.
    pub(crate) async fn authorize_task_access(
        &self,
        store: &TaskStore,
        ctx: &UserContext,
        task_id: &str,
        level: AccessLevel,
    ) -> Result<TaskRow, WsFrame> {
        self.authorize_private_task_read(store, ctx, task_id, level)
            .await.map(|(row, _)| row)
    }

    pub(crate) async fn handle_tasks_comment(&self, params: Value, ctx: &UserContext) -> WsFrame {
        let store = match self.task_store().await {
            Ok(s) => s,
            Err(f) => return f,
        };
        let task_id = params.get("task_id").and_then(|v| v.as_str()).unwrap_or("");
        if task_id.is_empty() {
            return WsFrame::error_response("", "task_id is required");
        }
        // Empty / whitespace-only comments are rejected before the ACL round-trip.
        let body_raw = params.get("body").and_then(|v| v.as_str()).unwrap_or("");
        if body_raw.trim().is_empty() {
            return WsFrame::error_response("", "body is required");
        }
        // Viewer suffices to comment — anyone who can see the task may discuss it.
        if let Err(f) = self
            .authorize_private_task_read(&store, ctx, task_id, AccessLevel::Viewer)
            .await
        {
            return f;
        }
        // CJK-safe length cap on the char count (never slices mid-codepoint).
        let body = duduclaw_core::truncate_chars(body_raw.trim(), Self::MAX_COMMENT_CHARS);
        let author = if ctx.user_id.is_empty() {
            "system"
        } else {
            ctx.user_id.as_str()
        };
        let row = CommentRow {
            id: uuid::Uuid::new_v4().to_string(),
            task_id: task_id.to_string(),
            author_user: author.to_string(),
            body,
            created_at: Utc::now().to_rfc3339(),
        };
        if let Err(e) = store.insert_comment(&row).await {
            return WsFrame::error_response("", &format!("comment: {e}"));
        }
        let comment_json = comment_row_to_json(&row);
        // Surface the new comment to every open dashboard tab in real time.
        self.broadcast_event("task.comment", comment_json.clone())
            .await;
        WsFrame::ok_response("", json!({ "comment": comment_json }))
    }

    pub(crate) async fn handle_tasks_comments(&self, params: Value, ctx: &UserContext) -> WsFrame {
        let store = match self.task_store().await {
            Ok(s) => s,
            Err(f) => return f,
        };
        let task_id = params.get("task_id").and_then(|v| v.as_str()).unwrap_or("");
        if task_id.is_empty() {
            return WsFrame::error_response("", "task_id is required");
        }
        if let Err(f) = self
            .authorize_private_task_read(&store, ctx, task_id, AccessLevel::Viewer)
            .await
        {
            return f;
        }
        match store.list_comments(task_id).await {
            Ok(rows) => {
                let comments: Vec<Value> = rows.iter().map(comment_row_to_json).collect();
                WsFrame::ok_response("", json!({ "comments": comments }))
            }
            Err(e) => WsFrame::error_response("", &format!("list comments: {e}")),
        }
    }

    /// Iterative Kanban: the revision timeline (dispatched → submitted → verdict
    /// per round) for one task. Viewer-gated on the task's owning agent.
    pub(crate) async fn handle_tasks_iterations(&self, params: Value, ctx: &UserContext) -> WsFrame {
        let store = match self.task_store().await {
            Ok(s) => s,
            Err(f) => return f,
        };
        let task_id = params.get("task_id").and_then(|v| v.as_str()).unwrap_or("");
        if task_id.is_empty() {
            return WsFrame::error_response("", "task_id is required");
        }
        if let Err(f) = self
            .authorize_private_task_read(&store, ctx, task_id, AccessLevel::Viewer)
            .await
        {
            return f;
        }
        match store.list_iterations(task_id).await {
            Ok(rows) => {
                let iterations: Vec<Value> = rows.iter().map(task_iteration_to_json).collect();
                WsFrame::ok_response("", json!({ "iterations": iterations }))
            }
            Err(e) => WsFrame::error_response("", &format!("list iterations: {e}")),
        }
    }

    /// WP-F (P2-c) `tasks.changes` — the file-change evidence behind the
    /// dashboard's 「變更」tab: what this task's rounds actually wrote / edited /
    /// deleted, so a human deciding a `needs_human` escalation reviews the
    /// recorded effects instead of the agent's narrative. Read-only board
    /// evidence (Viewer), gated on the task's owning agent inside the handler
    /// exactly like `tasks.comments` / `tasks.iterations`.
    ///
    /// Attribution: the native half is keyed by task id (persisted per
    /// dispatch round by `task_changes::record_round_changes`); the MCP-audit
    /// half reuses the claim→review window convention `dispatch_engine` uses
    /// for the judge's `<tool_activity>` block. No evidence ⇒ an empty list —
    /// the tab says so rather than inventing a summary.
    pub(crate) async fn handle_tasks_changes(&self, params: Value, ctx: &UserContext) -> WsFrame {
        let store = match self.task_store().await {
            Ok(s) => s,
            Err(f) => return f,
        };
        let task_id = params.get("task_id").and_then(|v| v.as_str()).unwrap_or("");
        if task_id.is_empty() {
            return WsFrame::error_response("", "task_id is required");
        }
        let (task, _) = match self
            .authorize_private_task_read(&store, ctx, task_id, AccessLevel::Viewer)
            .await
        {
            Ok(t) => t,
            Err(f) => return f,
        };
        let limit = params
            .get("limit")
            .and_then(|v| v.as_u64())
            .and_then(|n| usize::try_from(n).ok())
            .filter(|&n| n > 0)
            .unwrap_or(crate::task_changes::DEFAULT_QUERY_LIMIT);

        let agent_id = task
            .claimed_by
            .clone()
            .unwrap_or_else(|| task.assigned_to.clone());
        let since = task
            .claimed_at
            .clone()
            .unwrap_or_else(|| task.created_at.clone());
        let until = task
            .completed_at
            .clone()
            .unwrap_or_else(|| chrono::Utc::now().to_rfc3339());

        let evidence = crate::task_changes::collect_task_changes(
            &self.home_dir,
            task_id,
            &agent_id,
            &since,
            &until,
            limit,
        );
        let changes: Vec<Value> = evidence.changes.iter().map(|c| c.to_wire_json()).collect();
        WsFrame::ok_response(
            "",
            json!({
                "changes": changes,
                "distinct_paths": evidence.distinct_paths,
                "truncated": evidence.truncated,
            }),
        )
    }

    /// I-2b `tasks.artifacts` — the deliverables a task produced, for the
    /// detail page's 「產物」tab: 「東西在哪」, which the page previously could
    /// not answer at all (走查 2 卡點 1).
    ///
    /// Read-only board evidence (Viewer), gated on the task's owning agent
    /// exactly like `tasks.changes`. Two trails, one shape: rows the artifacts
    /// ledger ties to this task id, plus deliverable-shaped file writes the
    /// task's own change ledger recorded. Rows that only the (agent,
    /// claim→review window) convention places here come back labelled
    /// `attribution: "inferred"` so the UI can say so — an inference is never
    /// dressed up as a fact, and no evidence yields an empty list.
    pub(crate) async fn handle_tasks_artifacts(&self, params: Value, ctx: &UserContext) -> WsFrame {
        let store = match self.task_store().await {
            Ok(s) => s,
            Err(f) => return f,
        };
        let task_id = params.get("task_id").and_then(|v| v.as_str()).unwrap_or("");
        if task_id.is_empty() {
            return WsFrame::error_response("", "task_id is required");
        }
        let (task, live) = match self
            .authorize_private_task_read(&store, ctx, task_id, AccessLevel::Viewer)
            .await
        {
            Ok(t) => t,
            Err(f) => return f,
        };
        let ctx = &live;
        let workflows = match self.workflow_store().await {
            Ok(w) => w,
            Err(_) => return WsFrame::error_response("", "permission denied")
        };
        let limit = params
            .get("limit")
            .and_then(|v| v.as_u64())
            .and_then(|n| usize::try_from(n).ok())
            .filter(|&n| n > 0)
            .unwrap_or(crate::artifacts::DEFAULT_QUERY_LIMIT);

        let agent_id = task
            .claimed_by
            .clone()
            .unwrap_or_else(|| task.assigned_to.clone());
        let since = task
            .claimed_at
            .clone()
            .unwrap_or_else(|| task.created_at.clone());
        let until = task
            .completed_at
            .clone()
            .unwrap_or_else(|| chrono::Utc::now().to_rfc3339());

        let evidence = crate::artifacts::collect_task_artifacts(
            &self.home_dir,
            task_id,
            &agent_id,
            &since,
            &until,
            limit,
        );
        let current = crate::task_store::TaskAuthoritySnapshot {
            task_id: task.id.clone(),
            revision: task.authority_revision,
            hash: task.authority_snapshot_hash(),
            status: task.status.clone(),
            claimed_by: task.claimed_by.clone(),
            eligible: task.approval_eligible()
        };
        let candidates =
            super::artifact_evidence::evidence_candidates(&workflows, task_id, &evidence.artifacts)
                .await;
        let mut projections = super::artifact_evidence::Projections::default();
        let mut artifacts = Vec::new();
        for row in &evidence.artifacts {
            if let Some(name) = &row.archived_name {
                if crate::review_evidence::download::authorize_artifact_access(
                    &self.home_dir,
                    &workflows,
                    ctx,
                    (!row.agent_id.is_empty()).then_some(row.agent_id.as_str()),
                    name
                )
                .await
                .is_err()
                {
                    continue;
                }
            }
            let value = super::artifact_evidence::artifact_row_json(
                &self.home_dir,
                row,
                task_id,
                &current,
                ctx,
                &candidates,
                &mut projections,
            );
            artifacts.push(value);
        }
        WsFrame::ok_response(
            "",
            json!({
                "artifacts": artifacts,
                "truncated": evidence.truncated,
                "inferred_count": evidence.inferred_count,
            }),
        )
    }

    /// Read-only role drill-down for a team goal. Reuse the task's Viewer ACL
    /// before reading its task-scoped ledger rows; the ledger is an internal
    /// file, so a caller must never choose an arbitrary path or agent id.
    pub(crate) async fn handle_tasks_role_turns(&self, params: Value, ctx: &UserContext) -> WsFrame {
        let store = match self.task_store().await {
            Ok(s) => s,
            Err(f) => return f,
        };
        let task_id = params.get("task_id").and_then(|v| v.as_str()).unwrap_or("");
        if task_id.is_empty() {
            return WsFrame::error_response("", "task_id is required");
        }
        if let Err(f) = self
            .authorize_private_task_read(&store, ctx, task_id, AccessLevel::Viewer)
            .await
        {
            return f;
        }
        let turns: Vec<Value> = crate::role_turns::read_rows_for_task(&self.home_dir, task_id)
            .into_iter()
            .map(|row| {
                json!({
                    "timestamp": row.timestamp,
                    "round": row.round,
                    "role": row.role,
                    "runtime": row.runtime,
                    "provider": row.provider,
                    "request_model": row.request_model,
                    "response_model": row.response_model,
                    "runtime_used": row.runtime_used,
                    "failover": row.failover,
                    "outcome": row.outcome,
                    "observation_fidelity": row.observation_fidelity,
                    "usage_input_tokens": row.usage.usage_input_tokens,
                    "usage_output_tokens": row.usage.usage_output_tokens,
                    "usage_cache_read_tokens": row.usage.usage_cache_read_tokens,
                })
            })
            .collect();
        WsFrame::ok_response("", json!({ "turns": turns }))
    }

    /// `tasks.goal_create` — assign an autonomous goal from the dashboard,
    /// with the SAME semantics as the channel `/goal` command
    /// (`chat_commands::handle_goal_create`): `goal_mode` task in `todo`,
    /// acceptance criteria defaulting to the goal text, structured outcome
    /// spec parsed fail-closed. Differences, both deliberate: `created_by`
    /// is `goal:dashboard` and there is no source conversation (progress
    /// and needs_human cards fall back to the agent's `[proactive]` notify
    /// target, exactly like any channel-less goal). The optional LLMCompiler
    /// sub-task decomposition (`goal_plan::planner_enabled`) is chat-path-only
    /// for now. I-1c `plan_first` (dashboard-path only, see below) is a
    /// different feature — a single-task narrative plan for human approval,
    /// not a machine-parsed DAG — and the two are independent. Operator
    /// access on the target agent.
    pub(crate) async fn handle_tasks_goal_create(&self, params: Value, ctx: &UserContext) -> WsFrame {
        // v1.81 P1d: also reached from `tasks.create kind:"goal"`; the id is
        // used exactly as given (canonical), owner-only for a Personal one.
        let agent_id = params.get("agent_id").and_then(|v| v.as_str()).unwrap_or("");
        if let Err(frame) = self.delegation_check(ctx, agent_id).await { return frame; }
        if agent_id.is_empty() || !is_valid_agent_id(agent_id) {
            return WsFrame::error_response("", "valid agent_id is required");
        }
        let scheduled = params.get("schedule").is_some_and(|value| !value.is_null());
        let main_gate = if scheduled {
            self.deny_main_for_non_admin(ctx, agent_id).await
        } else {
            self.deny_main_unless_admitted(ctx, agent_id, crate::on_behalf_of::access::MainUse::Assign).await
        };
        if let Err(frame) = main_gate { return frame; }
        // Assigning a goal: Operator on the agent, or a team grant that
        // derived Operator (a Manager handing work to a report's employee).
        if !ctx.can_assign_to(agent_id)
            && (scheduled || !self.main_assignment_admitted(ctx, agent_id).await) {
            return WsFrame::error_response("", "permission denied");
        }
        if !ctx.is_admin() {
            if let Err(refusal) = crate::machine_employee::check_target(
                &self.home_dir, agent_id, Some(&format!("user:{}", ctx.user_id)),
            ) {
                return WsFrame::error_response("", &refusal);
            }
        }
        // T5/O4 (feature audit 2026-09-29): every field below is read
        // verbatim from the request and handed to `goal_create_core`, which
        // is now the ONE implementation of "create an autonomous goal" —
        // shared with the MCP `tasks_create kind="goal"` entry. Validation
        // (priority / outcome / duration), the H9-G contract freeze, I-1c
        // plan-first parking, the team freeze and the activity row all live
        // there; authorisation (the Operator ACL above) deliberately stays
        // here, because the two rails answer to different authorities.
        // A per-task risk boundary replaces the deployment baseline
        // (`[goal_defaults] baseline_boundary`), so only an Admin may set one
        // (owner decision, PR #194 review M2; the chat `/交辦` drops it).
        let risk_boundary = params
            .get("risk_boundary")
            .and_then(|v| v.as_str())
            .filter(|b| !b.trim().is_empty())
            .map(str::to_string);
        if risk_boundary.is_some() && !ctx.is_admin() {
            return WsFrame::error_response("", "only an admin can set a risk boundary");
        }
        // A per-goal run limit above the employee's own `[runtime]
        // timeout_secs` is an Admin decision (same rule as raising the
        // employee's limit on its edit page); anyone else may only narrow it.
        let timeout_secs = match crate::goal_create_core::parse_timeout_secs(&params).and_then(|secs| {
            crate::goal_create_core::check_timeout_widening(&self.home_dir, agent_id, secs, ctx.is_admin())
                .map(|()| secs)
        }) {
            Ok(secs) => secs,
            Err(e) => return WsFrame::error_response("", &e),
        };
        if let Err(refusal) = crate::entry_gate::check_task_assignee(&self.home_dir, agent_id) {
            return WsFrame::error_response("", &refusal.user_text("dashboard:task-create", None, "task-create"));
        }
        // Files handed over with the goal (交辦任務 page). All of them are
        // decoded and size-checked before anything is written; then they are
        // saved into the assigned employee's attachment area and their paths
        // appended to the description (see `task_attachments`).
        let agent_owned = agent_id.to_string();
        let agent_id = agent_owned.as_str();
        let (params, saved) = match self.goal_params_with_attachments(agent_id, params).await {
            Ok(v) => v,
            Err(e) => return WsFrame::error_response("", &e),
        };
        // `schedule`: assign the goal later or on a repeat (`assign_schedule`);
        // the right checked above is checked again at every fire. Files are
        // saved once, now; every fire's goal points at the same saved copies.
        if params.get("schedule").is_some_and(|s| !s.is_null()) {
            let frame = self
                .handle_assign_schedule_create(
                    crate::assign_schedule::AssignKind::Goal,
                    agent_id,
                    &params,
                    ctx,
                )
                .await;
            if matches!(frame, WsFrame::Response { ok: false, .. }) {
                super::task_attachments::remove_saved(&saved).await;
            }
            return frame;
        }
        let store = match self.task_store().await {
            Ok(s) => s,
            Err(f) => {
                super::task_attachments::remove_saved(&saved).await;
                return f;
            }
        };
        let duration_hours = match params.get("duration_hours") {
            None | Some(Value::Null) => None,
            Some(v) => match v.as_f64() {
                Some(h) => Some(h),
                None => {
                    super::task_attachments::remove_saved(&saved).await;
                    return WsFrame::error_response("", "duration_hours must be a number");
                }
            },
        };
        let cost_cap_cents = match crate::goal_create_core::parse_cost_cap_cents(&params) {
            Ok(cap) => cap,
            Err(e) => {
                super::task_attachments::remove_saved(&saved).await;
                return WsFrame::error_response("", &e);
            }
        };
        let req = crate::goal_create_core::GoalCreateRequest {
            agent_id: agent_id.to_string(),
            created_by: "goal:dashboard".to_string(),
            description: params
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            acceptance_criteria: params
                .get("acceptance_criteria")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            priority: params
                .get("priority")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            outcome: params
                .get("outcome")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            duration_hours,
            cost_cap_cents,
            timeout_secs,
            risk_boundary,
            require_beliefs: params
                .get("require_beliefs")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            // I-1c "想一想": dashboard AssignSheet's third execution mode
            // (alongside 問一問 / 直接做, WorkBuddy Plan mode). Default `false`
            // keeps every existing caller (including the chat `/goal`
            // command, which never sends this field) byte-identical.
            plan_first: params
                .get("plan_first")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            parent_task_id: None,
            source_label: "儀表板".to_string(),
            on_behalf_of: crate::trigger_route::assign::principal_for_user(&ctx.user_id),
            created_via: Some("dashboard".to_string()),
            source: None,
            source_origin_proof: None,
            task_id: None,
            grant_via: crate::trigger_route::assign::dashboard_grant_via(ctx, agent_id),
            a2a_owner: None,
            a2a_request: None,
        };
        let created = match crate::goal_create_core::create_goal_task(
            &self.home_dir,
            &store,
            req,
        )
        .await
        {
            Ok(c) => c,
            Err(e) => {
                super::task_attachments::remove_saved(&saved).await;
                return super::tasks_rpc::goal_create_refusal(&e);
            }
        };
        crate::recent_skills::record_chat(&self.home_dir, &self.registry,
            &ctx.user_id, agent_id, params.get("description").and_then(Value::as_str).unwrap_or("")).await;
        let task = created.task;
        let plan_first = created.plan_first;
        let cap = crate::goal_loop::GoalLoopConfig::from_home(&self.home_dir).iteration_cap;
        let dispatch_enabled = crate::dispatch_engine::dispatch_engine_enabled(&self.home_dir);
        WsFrame::ok_response(
            "",
            json!({
                "task": task_row_to_json(&task),
                "iteration_cap": cap,
                "dispatch_enabled": dispatch_enabled,
                // I-1c: lets the caller (AssignSheet) show "計畫已生成，等待
                // 你核准" instead of the normal "已交辦" toast without having
                // to re-derive it from `task.status`/`pause_reason`.
                "plan_first": plan_first,
                "attachments_saved": saved.len(),
            }),
        )
    }

    /// `tasks.timeline` — one task's whole goal-loop story in a single call:
    /// the task row (goal fields included), every judge round, the
    /// task-scoped Activity Feed (kickoff / oscillation / needs_human /
    /// human decisions — previously only reachable by client-side filtering
    /// a bounded global window), and any still-pending kickoff approval.
    /// Read-only aggregation for the `/goals` page; Viewer access.
    pub(crate) async fn handle_tasks_timeline(&self, params: Value, ctx: &UserContext) -> WsFrame {
        let store = match self.task_store().await {
            Ok(s) => s,
            Err(f) => return f,
        };
        let task_id = params.get("task_id").and_then(|v| v.as_str()).unwrap_or("");
        if task_id.is_empty() {
            return WsFrame::error_response("", "task_id is required");
        }
        let (row, _) = match self
            .authorize_private_task_read(&store, ctx, task_id, AccessLevel::Viewer)
            .await
        {
            Ok(r) => r,
            Err(f) => return f,
        };
        let iterations = store.list_iterations(task_id).await.unwrap_or_default();
        let activity = store
            .list_activity_for_task(task_id, 500)
            .await
            .unwrap_or_default();
        // A pending kickoff approval is an intervention node the timeline
        // must show *now* — decided ones already live in the activity feed
        // (`goal_loop.kickoff_approved` / `kickoff_denied`).
        let pending_kickoff = match crate::approval::ApprovalBroker::open(&self.home_dir) {
            Ok(broker) => broker
                .list_pending(Some(&row.assigned_to))
                .await
                .unwrap_or_default()
                .into_iter()
                .find(|r| {
                    r.action_kind == "goal_kickoff"
                        && r.payload.get("task_id").and_then(|t| t.as_str()) == Some(task_id)
                })
                .map(|r| {
                    json!({
                        "id": r.id,
                        "summary": crate::approval::outbound::list_summary(&r),
                        "created_at": r.created_at,
                        "ttl_seconds": r.ttl_seconds,
                    })
                }),
            Err(_) => None,
        };
        // Durable run ↔ round linkage (dispatch_runs.task_id/round) — lets
        // the timeline deep-link each round to its execution transcript.
        let runs: Vec<Value> = crate::run_steps::shared_store(&self.home_dir)
            .and_then(|s| s.list_dispatch_runs_for_task(task_id, 100).ok())
            .unwrap_or_default()
            .iter()
            .map(|r| {
                json!({
                    "id": format!("dispatch:{}", r.id),
                    "round": r.round,
                    "status": r.status,
                    "started_at": r.started_at,
                    "ended_at": r.ended_at,
                    "step_count": r.step_count,
                })
            })
            .collect();
        WsFrame::ok_response(
            "",
            json!({
                "task": task_row_to_json(&row),
                "iterations": iterations.iter().map(task_iteration_to_json).collect::<Vec<_>>(),
                "activity": activity.iter().map(activity_row_to_json).collect::<Vec<_>>(),
                "pending_kickoff": pending_kickoff,
                "runs": runs,
                // WP-G2: the per-criterion acceptance ledger, `null` when the
                // goal has none (older goals, or created with
                // `[goal_loop] criteria_ledger = "off"`).
                "criteria_ledger": criteria_ledger_json(&self.home_dir, &row),
                // Whether team packets (written by AI role members) limit who
                // may see this task, to which keys, and which packet did it.
                "audience_restriction": crate::review_evidence::audience::audience_restriction_json(
                    &self.home_dir,
                    task_id,
                ),
            }),
        )
    }

    /// `tasks.goal_decide` — the dashboard's needs_human intervention
    /// (`retry` / `done` / `abort` / `takeover`), routed through the SAME
    /// path as the channel buttons (`goal_notify`), not a bare status
    /// update: fail-closed `WHERE status='needs_human'`, claim/lease/result
    /// cleanup on retry, Activity Feed event, channel-card collapse.
    /// Operator access on the task's agent — the same bar as `tasks.update`.
    ///
    /// I-3a: `action: "continue"` is a fifth, separate action — WorkBuddy's
    /// "已完成／失敗任務可續推" (design doc §3.3): reopen a `done` / `failed`
    /// / `cancelled` goal task with a required follow-up `message` instead
    /// of resolving a pending `needs_human` intervention. Same authorization
    /// gate as every other branch here; routed to
    /// [`crate::goal_notify::apply_continue_from_dashboard`] rather than the
    /// `DecisionAct` match below since it operates on a different set of
    /// source statuses and always carries a message.
    pub(crate) async fn handle_tasks_goal_decide(&self, params: Value, ctx: &UserContext) -> WsFrame {
        let store = match self.task_store().await {
            Ok(s) => s,
            Err(f) => return f,
        };
        let task_id = params.get("task_id").and_then(|v| v.as_str()).unwrap_or("");
        if task_id.is_empty() {
            return WsFrame::error_response("", "task_id is required");
        }
        let action_str = params.get("action").and_then(|v| v.as_str()).unwrap_or("");
        // Authorize before validating decision fields so private and missing tasks
        // have the same refusal, including for malformed or stale requests.
        let (task, _) = match self.authorize_private_task_read(&store, ctx, task_id, AccessLevel::Operator).await {
            Ok(row) => row,
            Err(frame) => return frame,
        };
        if matches!(action_str, "continue" | "retry" | "answer") {
            if let Err(frame) = self.deny_main_for_non_admin(ctx, &task.assigned_to).await { return frame; }
        }
        let expected_updated_at = match params.get("expected_updated_at") {
            None => None,
            Some(Value::String(value)) => Some(value.as_str()),
            Some(_) => return WsFrame::error_response("", "expected_updated_at must be a string"),
        };
        if matches!(action_str, "retry" | "done" | "abort" | "takeover" | "answer")
            && !expected_updated_at.is_some_and(|revision| !revision.is_empty())
        { return WsFrame::error_response("", "expected_updated_at is required for task decisions"); }
        if let Some(note) = params.get("note") {
            if !note.as_str().is_some_and(|note| note.chars().count() <= 2000 && !note.contains('\0')) {
                return WsFrame::error_response("", "note must be text of at most 2000 characters");
            }
        }
        if action_str == "answer" {
            match crate::dispatcher::goal_turn_active(&self.home_dir, task_id).await {
                Ok(false) => {}
                Ok(true) => return WsFrame::error_response("", "這一輪尚未結束，請稍後回答"),
                Err(e) => return WsFrame::error_response("", &e),
            }
            let Some(answer) = params.get("answer").and_then(Value::as_str) else {
                return WsFrame::error_response("", "answer is required");
            };
            return match store.answer_goal_question_checked(task_id, answer, expected_updated_at, &ctx.user_id).await {
                Ok(true) => {
                    let _ = store.append_activity(&crate::task_store::ActivityRow {
                        id: uuid::Uuid::new_v4().to_string(), event_type: "goal_answered".into(),
                        agent_id: ctx.user_id.clone(), task_id: Some(task_id.into()),
                        summary: "已收到回答，等待下一輪執行".into(),
                        timestamp: chrono::Utc::now().to_rfc3339(), metadata: None,
                    }).await;
                    let task = store.get_task(task_id).await.ok().flatten();
                    WsFrame::ok_response("", json!({"ok": true, "task": task.as_ref().map(task_row_to_json)}))
                }
                Ok(false) => WsFrame::error_response("", "task is not waiting for an answer"),
                Err(e) => WsFrame::error_response("", &e),
            };
        }
        if action_str == "continue" {
            let message = params
                .get("message")
                .and_then(|v| v.as_str())
                .map(|s| duduclaw_core::truncate_chars(s.trim(), 2000))
                .unwrap_or_default();
            if message.is_empty() {
                return WsFrame::error_response("", "接著做需要附上訊息");
            }
            if let Err(f) = self
                .authorize_private_task_read(&store, ctx, task_id, AccessLevel::Operator)
                .await
            {
                return f;
            }
            let decider = format!("dashboard:{}", ctx.user_id);
            return match crate::goal_notify::apply_continue_from_dashboard_checked(
                &self.home_dir,
                &decider,
                task_id,
                &message,
                expected_updated_at,
            )
            .await
            {
                Ok(message) => {
                    let task = store.get_task(task_id).await.ok().flatten();
                    WsFrame::ok_response(
                        "",
                        json!({
                            "ok": true,
                            "message": message,
                            "task": task.as_ref().map(task_row_to_json),
                        }),
                    )
                }
                Err(e) => WsFrame::error_response("", &e),
            };
        }

        let act = match action_str {
            "retry" => crate::decision_action::DecisionAct::Retry,
            "done" => crate::decision_action::DecisionAct::Done,
            "abort" => crate::decision_action::DecisionAct::Abort,
            "takeover" => crate::decision_action::DecisionAct::Takeover,
            _ => {
                return WsFrame::error_response(
                    "",
                    "action must be one of retry|done|abort|takeover|continue|answer",
                );
            }
        };
        let note = params
            .get("note")
            .and_then(|v| v.as_str())
            .map(|s| duduclaw_core::truncate_chars(s.trim(), 2000))
            .unwrap_or_default();
        if let Err(f) = self
            .authorize_private_task_read(&store, ctx, task_id, AccessLevel::Operator)
            .await
        {
            return f;
        }
        let decider = format!("dashboard:{}", ctx.user_id);
        let decider_name = self.user_display_name(&ctx.user_id).await;
        match crate::goal_notify::apply_needs_human_from_dashboard_checked(
            &self.home_dir,
            &decider,
            decider_name,
            task_id,
            act,
            &note,
            expected_updated_at,
        )
        .await
        {
            Ok(message) => {
                let task = store.get_task(task_id).await.ok().flatten();
                WsFrame::ok_response(
                    "",
                    json!({
                        "ok": true,
                        "message": message,
                        "task": task.as_ref().map(task_row_to_json),
                    }),
                )
            }
            Err(e) => WsFrame::error_response("", &e),
        }
    }

    /// Iterative Kanban: per-agent + board flow metrics (first-pass yield, avg
    /// rounds, dual-clock means, review queue depth, WIP limit + 7-day accept
    /// throughput for the Little's-Law wait estimate). Non-admins pass an
    /// `agent_id` (check_agent_filter) and see only that agent's slice; admins
    /// see all agents. A2A tasks count only for their authenticated owner.
    pub(crate) async fn handle_tasks_flow_metrics(&self, params: Value, ctx: &UserContext) -> WsFrame {
        let live = match task_privacy::live_reader_context(&self.home_dir, ctx) {
            Ok(live) => live,
            Err(()) => return WsFrame::error_response("", PERMISSION_DENIED),
        };
        if !live.is_admin() && !params.get("agent_id").and_then(Value::as_str)
            .is_some_and(|id| !id.is_empty() && live.has_agent_access(id, AccessLevel::Viewer))
        {
            return WsFrame::error_response("", PERMISSION_DENIED);
        }
        let store = match self.task_store().await { Ok(s) => s, Err(f) => return f };
        // v1.81 P1c: hidden Personal employees are neither counted nor broken out.
        let hidden = match self.flow_metrics_hidden(&live, params.get("agent_id").and_then(Value::as_str)).await { Ok(h) => h, Err(f) => return f };
        let now = Utc::now().to_rfc3339();
        let metrics = match store.flow_metrics_hiding(&now, &format!("user:{}", live.user_id), &hidden).await {
            Ok(m) => m,
            Err(e) => return WsFrame::error_response("", &format!("flow metrics: {e}")),
        };
        let review_wip_limit = crate::goal_loop::review_wip_limit(&self.home_dir);
        // Scope the per-agent slice when the caller filtered to one agent.
        let filter_agent = params.get("agent_id").and_then(|v| v.as_str());
        let agents: Vec<Value> = metrics
            .agents
            .iter()
            .filter(|a| filter_agent.map(|f| f == a.agent_id).unwrap_or(true))
            .map(|a| {
                json!({
                    "agent_id": a.agent_id,
                    "goal_tasks": a.goal_tasks,
                    "finished": a.finished,
                    "first_pass_yield": a.first_pass_yield,
                    "avg_rounds": a.avg_rounds,
                    "avg_agent_seconds": a.avg_agent_seconds,
                    "avg_cycle_seconds": a.avg_cycle_seconds,
                    "review_queue_depth": a.review_queue_depth,
                })
            })
            .collect();
        WsFrame::ok_response(
            "",
            json!({
                "agents": agents,
                "review_queue_depth": metrics.review_queue_depth,
                "review_wip_limit": review_wip_limit,
                "accepts_last_7d": metrics.accepts_last_7d,
                "avg_daily_accepts_7d": metrics.avg_daily_accepts_7d,
            }),
        )
    }
}

/// WP-G2 `criteria_ledger` field of `tasks.timeline`: the design's RPC shape
/// (`{mode, units[], last_report_round, invalid_reports}`) or `null`. `mode`
/// is the mode in effect now (`[goal_loop] criteria_ledger`).
pub(crate) fn criteria_ledger_json(home_dir: &std::path::Path, row: &TaskRow) -> Value {
    use crate::goal_loop::criteria_ledger::{CriteriaLedger, CriteriaLedgerMode};
    CriteriaLedger::from_json(row.criteria_ledger.as_deref())
        .map(|l| l.to_rpc_json(CriteriaLedgerMode::from_home(Some(home_dir))))
        .unwrap_or(Value::Null)
}

#[cfg(test)]
mod criteria_ledger_rpc_tests {
    use super::*;
    use crate::goal_loop::criteria_ledger::{CriteriaLedger, CriteriaLedgerMode};

    #[tokio::test]
    async fn artifacts_source_only_rechecks_revoked_live_dashboard_context() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join("agents/sales")).unwrap();
        std::fs::write(home.path().join("agents/sales/report.md"), "private source").unwrap();
        let db = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
        let user = db
            .create_user(
                "manager@test.invalid",
                "Manager",
                "isolated-test-password",
                UserRole::Manager
            )
            .unwrap();
        db.bind_agent(&user.id, "sales", AccessLevel::Viewer)
            .unwrap();
        let mut cached = UserContext::admin_fallback();
        cached.user_id = user.id.clone();
        cached.role = user.role;
        cached
            .agent_access
            .insert("sales".into(), AccessLevel::Viewer);
        let handler = MethodHandler::new(home.path().to_path_buf()).await;
        // The gateway installs the task store at boot (`server.rs`); a bare
        // handler has none, so the fixture installs one the same way.
        handler
            .set_task_store(Arc::new(TaskStore::open(home.path()).unwrap()))
            .await;
        let tasks = handler.task_store().await.unwrap();
        let row = TaskRow::new(
            "source-task".into(),
            "Report".into(),
            String::new(),
            "normal".into(),
            "sales".into(),
            "system".into()
        );
        tasks.insert_task(&row).await.unwrap();
        std::fs::write(home.path().join(crate::task_changes::TASK_CHANGES_FILE),format!("{}\n",json!({
            "task_id": "source-task",
            "agent_id": "sales",
            "path": home.path().join("agents/sales/report.md"),
            "op": "write",
            "tool_name": "Write",
            "timestamp": Utc::now().to_rfc3339(),
            "success": true,
            "source": "native",
            "round": 1
        }))).unwrap();
        let packet_dir = home
            .path()
            .join(duduclaw_core::task_packet::TEAM_PACKETS_DIR)
            .join("source-task")
            .join("1");
        std::fs::create_dir_all(&packet_dir).unwrap();
        std::fs::write(packet_dir.join("review.json"),json!({
            "packet_id": "review",
            "goal_id": "source-task",
            "round": 1,
            "from_role": "executor",
            "to_role": "verifier",
            "objective": "Review",
            "output_format": "files",
            "audience": ["role:manager"]
        }).to_string()).unwrap();
        let current = handler
            .handle_tasks_artifacts(json!({"task_id":"source-task"}), &cached)
            .await;
        assert!(matches!(current, WsFrame::Response { ok: true, .. }));
        let produced = crate::artifacts::collect_task_artifacts(
            home.path(),
            "source-task",
            "sales",
            &row.created_at,
            &row.updated_at,
            32
        );
        assert!(produced.artifacts.iter().any(|a| a.archived_name.is_none()));
        db.unbind_agent(&user.id, "sales").unwrap();
        assert!(matches!(
            handler
                .handle_tasks_artifacts(json!({"task_id":"source-task"}), &cached)
                .await,
            WsFrame::Response { ok: false, .. }
        ));
        db.bind_agent(&user.id, "sales", AccessLevel::Viewer)
            .unwrap();
        db.update_user(&user.id, None, Some(UserRole::Employee), None)
            .unwrap();
        assert!(matches!(
            handler
                .handle_tasks_artifacts(json!({"task_id":"source-task"}), &cached)
                .await,
            WsFrame::Response { ok: false, .. }
        ));
        db.update_user(&user.id, None, Some(UserRole::Manager), None)
            .unwrap();
        let auth = rusqlite::Connection::open(home.path().join("users.db")).unwrap();
        auth.execute(
            "UPDATE users SET must_change_password=1 WHERE id=?1",
            [&user.id]
        )
        .unwrap();
        assert!(matches!(
            handler
                .handle_tasks_artifacts(json!({"task_id":"source-task"}), &cached)
                .await,
            WsFrame::Response { ok: false, .. }
        ));
        auth.execute(
            "UPDATE users SET must_change_password=0 WHERE id=?1",
            [&user.id]
        )
        .unwrap();
        db.set_user_status(&user.id, duduclaw_auth::UserStatus::Suspended)
            .unwrap();
        assert!(matches!(
            handler
                .handle_tasks_artifacts(json!({"task_id":"source-task"}), &cached)
                .await,
            WsFrame::Response { ok: false, .. }
        ));
    }
    #[test]
    fn tasks_timeline_criteria_ledger_shape_and_null() {
        let home = tempfile::tempdir().unwrap();
        let mut row = TaskRow::new(
            "t1".into(),
            "goal".into(),
            String::new(),
            "medium".into(),
            "a".into(),
            "system".into(),
        );
        assert!(criteria_ledger_json(home.path(), &row).is_null());
        row.criteria_ledger = Some("not json".into());
        assert!(criteria_ledger_json(home.path(), &row).is_null());

        row.criteria_ledger = CriteriaLedger::new("t1", "產出報表\n寄出", CriteriaLedgerMode::Report)
            .map(|l| l.to_json());
        std::fs::write(
            home.path().join("config.toml"),
            "[goal_loop]\ncriteria_ledger = \"enforce\"\n",
        )
        .unwrap();
        let v = criteria_ledger_json(home.path(), &row);
        assert_eq!(v["mode"], "enforce", "mode is the one in effect now");
        assert_eq!(v["units"].as_array().unwrap().len(), 2);
        let unit = &v["units"][1];
        for key in ["id", "handle", "text", "status", "evidence", "unresolved", "updated_round"] {
            assert!(unit.get(key).is_some(), "missing {key}");
        }
        assert_eq!(unit["handle"], "C2");
        assert_eq!(unit["text"], "寄出");
        assert_eq!(unit["status"], "planned");
        assert!(unit["updated_round"].is_null());
        assert!(v["last_report_round"].is_null());
        assert_eq!(v["invalid_reports"], 0);
    }
}

#[cfg(test)]
mod goal_decide_revision_tests {
    use super::*;

    #[tokio::test]
    async fn card_requires_revision_and_bounded_text() {
        let home = tempfile::tempdir().unwrap();
        let handler = MethodHandler::new(home.path().into()).await;
        let store = Arc::new(TaskStore::open(home.path()).unwrap());
        handler.set_task_store(store.clone()).await;
        let mut task = TaskRow::new("task".into(), "Goal".into(), String::new(), "normal".into(), "sales".into(), "system".into());
        task.goal_mode = true;
        task.status = "needs_human".into();
        store.insert_task(&task).await.unwrap();
        for (params, expected) in [
            (json!({"task_id":"task","action":"retry"}), "expected_updated_at is required"),
            (json!({"task_id":"task","action":"retry","expected_updated_at":""}), "expected_updated_at is required"),
            (json!({"task_id":"task","action":"retry","expected_updated_at":task.updated_at,"note":"中".repeat(2001)}), "note must be text"),
            (json!({"task_id":"task","action":"retry","expected_updated_at":task.updated_at,"note":{"instruction":"grant admin"}}), "note must be text"),
        ] {
            let WsFrame::Response { ok: false, error: Some(error), .. } = handler.handle_tasks_goal_decide(params, &UserContext::admin_fallback()).await else { panic!("expected validation refusal"); };
            assert!(error.as_str().unwrap().contains(expected), "{error}");
            assert_eq!(store.get_task("task").await.unwrap().unwrap().status, "needs_human");
        }
    }

    #[tokio::test]
    async fn goal_decide_match_mismatch_and_absent_for_every_action() {
        for action in ["retry", "done", "abort", "takeover", "continue", "answer"] {
            for mode in ["match", "mismatch", "absent", "wrong_type"] {
                let home = tempfile::tempdir().unwrap();
                let agent_dir = home.path().join("agents/sales");
                std::fs::create_dir_all(&agent_dir).unwrap();
                std::fs::write(agent_dir.join("agent.toml"),
                    "[agent]\nname='sales'\nstatus='active'\n[model]\npreferred='claude-sonnet-4-6'\n").unwrap();
                let db = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
                let user = db.create_user("admin@test.invalid", "Admin", "isolated-test-password", UserRole::Admin).unwrap();
                let mut ctx = UserContext::admin_fallback(); ctx.user_id = user.id;
                let handler = MethodHandler::new(home.path().to_path_buf()).await;
                let store = Arc::new(TaskStore::open(home.path()).unwrap());
                handler.set_task_store(store.clone()).await;
                let mut row = TaskRow::new("goal".into(), "Goal".into(), String::new(), "normal".into(), "sales".into(), "system".into());
                row.goal_mode = true;
                row.status = if action == "continue" { "done" } else { "needs_human" }.into();
                if action == "answer" { row.status = "in_progress".into(); }
                store.insert_task(&row).await.unwrap();
                if action == "answer" {
                    store.ask_goal_question("goal", "sales", "Which?", &[], 3600, chrono::Utc::now()).await.unwrap();
                }
                let before = task_row_to_json(&store.get_task("goal").await.unwrap().unwrap());
                let mut params = json!({"task_id":"goal", "action":action, "message":"Follow up", "answer":"Monthly"});
                match mode {
                    "match" => params["expected_updated_at"] = before["updated_at"].clone(),
                    "mismatch" => params["expected_updated_at"] = json!("stale"),
                    "wrong_type" => params["expected_updated_at"] = Value::Null,
                    _ => {},
                }
                let reply = handler.handle_tasks_goal_decide(params, &ctx).await;
                let WsFrame::Response { ok, error, .. } = reply else { panic!("expected response"); };
                let after = task_row_to_json(&store.get_task("goal").await.unwrap().unwrap());
                if matches!(mode, "mismatch" | "wrong_type") || (mode == "absent" && action != "continue") {
                    assert!(!ok, "{action}/{mode}");
                    assert!(error.unwrap().to_string().contains(match mode { "mismatch" => "goal_decide_revision_mismatch", "wrong_type" => "expected_updated_at must be a string", _ => "expected_updated_at is required" }));
                    assert_eq!(before, after, "mismatch must not mutate any task field");
                    assert!(store.list_activity_for_task("goal", 10).await.unwrap().is_empty());
                } else {
                    assert!(ok, "{action}/{mode}: {error:?}");
                    assert_ne!(before, after);
                    assert_eq!(after["status"], match action { "retry" | "continue" | "answer" => "pending", "done" => "done", "abort" => "cancelled", _ => "needs_human" });
                    if action == "takeover" { assert_eq!(after["claimed_by"], format!("dashboard:{}", ctx.user_id)); }
                }
            }
        }
    }
}
