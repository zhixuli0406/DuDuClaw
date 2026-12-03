//! Split out of the pre-split `handlers.rs` (P12b). Pure movement.

#[allow(unused_imports)]
use super::*;

/// A supplied destination must still be in the live employee roster on disk.
pub(super) fn task_assignee_refusal(home: &std::path::Path, assignee: Option<&str>) -> Option<WsFrame> {
    duduclaw_core::agent_seats::validate_task_assignee(home, assignee).err().map(|message| {
        WsFrame::Response {
            id: String::new(),
            ok: false,
            payload: None,
            error: Some(json!({
                "code": duduclaw_core::agent_seats::TASK_ASSIGNEE_ERROR_CODE,
                "message": message,
            })),
        }
    })
}

/// Authorization is the caller's responsibility. Preserve roster errors, but
/// classify a malformed profile with the same refusal used by task creation.
fn task_reassignment_refusal(home: &std::path::Path, current: &str, dest: &str) -> Option<WsFrame> {
    if let Some(frame) = task_assignee_refusal(home, Some(dest)) {
        if let Some(refusal) = crate::entry_gate::malformed_assignee_refusal(home, dest) {
            return Some(WsFrame::error_response("", &refusal.user_text(
                "dashboard:task-update", None, "task-update",
            )));
        }
        return Some(frame);
    }
    if !dest.is_empty() && dest != current {
        if let Err(refusal) = crate::entry_gate::check_task_assignee(home, dest) {
            return Some(WsFrame::error_response("", &refusal.user_text(
                "dashboard:task-update", None, "task-update",
            )));
        }
    }
    None
}

/// Preserve the structured assignee error from the shared goal core.
pub(super) fn goal_create_refusal(message: &str) -> WsFrame {
    if message == duduclaw_core::agent_seats::TASK_ASSIGNEE_ERROR_MESSAGE {
        WsFrame::Response {
            id: String::new(), ok: false, payload: None,
            error: Some(json!({
                "code": duduclaw_core::agent_seats::TASK_ASSIGNEE_ERROR_CODE,
                "message": message,
            })),
        }
    } else {
        WsFrame::error_response("", message)
    }
}

// ═══════════════════════════════════════════════════════════════
// Task Board, Activity Feed, Autopilot, Shared Skills handlers
// ═══════════════════════════════════════════════════════════════
impl MethodHandler {
    // ── Store accessors ─────────────────────────────────────

    pub(crate) async fn task_store(&self) -> Result<Arc<TaskStore>, WsFrame> {
        self.task_store
            .read()
            .await
            .clone()
            .ok_or_else(|| WsFrame::error_response("", "Task store not initialized"))
    }

    pub(crate) async fn ap_store(&self) -> Result<Arc<AutopilotStore>, WsFrame> {
        self.autopilot_store
            .read()
            .await
            .clone()
            .ok_or_else(|| WsFrame::error_response("", "Autopilot store not initialized"))
    }

    /// Broadcast an event via the injected event_tx (best-effort, no error on failure).
    pub(crate) async fn broadcast_event(&self, event: &str, payload: Value) {
        // Both the direct RPC and events.db paths carry the same compact
        // task invalidation. A dashboard must refetch through task privacy.
        let payload = if matches!(event, "task.created" | "task.updated") {
            json!({"id": payload.get("id"), "assigned_to": payload.get("assigned_to"), "status": payload.get("status")})
        } else { payload };
        if let Some(tx) = self.event_tx.read().await.as_ref() {
            let frame = WsFrame::Event {
                event: event.to_string(),
                payload,
                seq: None,
                state_version: None,
                boot_id: None,
            };
            let _ = tx.send(serde_json::to_string(&frame).unwrap_or_default());
        }
    }

    // ── Task handlers ───────────────────────────────────────

    /// Live reader for a task listing. `check_agent_filter!` ran on the
    /// connection's cached identity; the filtered agent is re-checked on the
    /// live one so an unbound or downgraded session stops listing at once.
    pub(crate) fn task_list_reader(
        &self,
        ctx: &UserContext,
        agent_id: Option<&str>,
    ) -> Result<TaskReader<'_>, WsFrame> {
        let reader = TaskReader::new(&self.home_dir, ctx)?;
        if !reader.live().is_admin()
            && !agent_id.is_some_and(|a| reader.live().has_agent_access(a, AccessLevel::Viewer))
        {
            return Err(WsFrame::error_response("", PERMISSION_DENIED));
        }
        Ok(reader.admit_scope(agent_id))
    }

    /// [`Self::task_list_reader`] for the task board (`tasks.list`,
    /// `tasks.list_page`): a Manager may also list an employee they may
    /// assign to through a report. Content stays behind
    /// `TaskReader::can_read` (direct Viewer and the task's audience), so a
    /// team-only reader gets board cards.
    pub(crate) fn task_board_reader(
        &self,
        ctx: &UserContext,
        agent_id: Option<&str>,
    ) -> Result<TaskReader<'_>, WsFrame> {
        let reader = TaskReader::new(&self.home_dir, ctx)?;
        let live = reader.live();
        let allowed = live.is_admin()
            || agent_id.is_some_and(|a| {
                live.has_agent_access(a, AccessLevel::Viewer) || live.can_assign_to(a)
            });
        if !allowed {
            return Err(WsFrame::error_response("", PERMISSION_DENIED));
        }
        Ok(reader.admit_scope(agent_id))
    }

    /// The "在 <通道> 中開啟" fields of a listed task: `channel` and a
    /// conversation link resolved from the `/goal` source conversation.
    /// Only a reader who may read the task's content gets them; for a board
    /// card (a Manager listing a report's employee, an audience-restricted
    /// task) both are null, since the link names the conversation the
    /// employee works in.
    pub(crate) async fn set_channel_fields(&self, reader: &TaskReader<'_>, r: &TaskRow, v: &mut Value) {
        if !reader.can_read_row(r) {
            v["channel"] = Value::Null;
            v["channel_link"] = Value::Null;
            return;
        }
        let channel_link = match (r.source_channel.as_deref(), r.source_chat_id.as_deref()) {
            (Some(channel), Some(chat_id)) if !channel.is_empty() && !chat_id.is_empty() => {
                // W2-7: Discord's guild id was snapshotted onto this row at
                // `/goal` creation time (see `channel_link.rs` module docs)
                // — pass it through rather than re-resolving it live.
                crate::channel_link::resolve_conversation_link(
                    &self.home_dir,
                    channel,
                    chat_id,
                    None,
                    r.source_discord_guild_id.as_deref(),
                )
                .await
            }
            _ => None,
        };
        v["channel"] = json!(r.source_channel);
        v["channel_link"] = json!(channel_link);
    }

    /// Batch visible capped goals into one telemetry query; private board
    /// cards do not acquire cost fields or expose their task-tree spend.
    async fn set_goal_cost_fields(
        &self,
        store: &TaskStore,
        reader: &TaskReader<'_>,
        rows: &[TaskRow],
        tasks: &mut [Value],
    ) {
        let default_cap =
            crate::goal_loop::GoalLoopConfig::cost_cap_default_from_home(&self.home_dir);
        let mut ids = Vec::new();
        for (row, value) in rows.iter().zip(tasks.iter_mut()) {
            if !row.goal_mode || !reader.can_read_row(row) {
                continue;
            }
            if default_cap.is_err()
                && !matches!(row.status.as_str(), "done" | "failed" | "cancelled")
            {
                // A live notice, not a task mutation: it clears when config
                // is repaired and keeps any existing blocked reason visible.
                let notice = "目標花費上限設定無法讀取或格式錯誤，已暫停派工。請檢查 [goal_loop] default_cost_cap_cents（須為非負整數，0 代表不限額）。";
                value["blocked_reason"] = json!(match row.blocked_reason.as_deref() {
                    Some(reason) if !reason.is_empty() => format!("{notice}\n{reason}"),
                    _ => notice.to_string(),
                });
            }
            let cap = row
                .cost_cap_cents
                .or_else(|| default_cap.as_ref().ok().copied().filter(|cap| *cap > 0));
            value["effective_cost_cap_cents"] = json!(cap);
            if cap.is_some() {
                value["measured_spent_cents"] = Value::Null;
                ids.push(row.id.clone());
            }
        }
        if ids.is_empty() {
            return;
        }
        let source = crate::responsibility::TelemetryCostSource::new(&self.home_dir);
        if let Ok(spend) = crate::responsibility::cost::tree_spent(store, &source, &ids).await {
            for (row, value) in rows.iter().zip(tasks.iter_mut()) {
                if value.get("measured_spent_cents").is_some() {
                    value["measured_spent_cents"] = match spend.get(&row.id) {
                        Some(cost) if cost.unmeasured > 0 => Value::Null,
                        Some(cost) => json!(cost.cost),
                        None => json!(0),
                    };
                }
            }
        }
    }

    pub(crate) async fn handle_tasks_list(&self, params: Value, ctx: &UserContext) -> WsFrame {
        // Absence preserves the board API; every supplied value must narrow it.
        let limit = match params.get("limit") {
            None => None,
            Some(value) => match value.as_u64().filter(|n| (1..=1000).contains(n)) {
                Some(n) => Some(n as usize),
                None => return WsFrame::error_response("", "limit must be an integer between 1 and 1000"),
            },
        };
        let store = match self.task_store().await {
            Ok(s) => s,
            Err(f) => return f,
        };
        let status = params.get("status").and_then(|v| v.as_str());
        let agent_id = params.get("agent_id").and_then(|v| v.as_str());
        let reader = match self.task_board_reader(ctx, agent_id) {
            Ok(r) => r,
            Err(f) => return f,
        };
        let priority = params.get("priority").and_then(|v| v.as_str());
        // Goal-scoped callers (the `/goals` page) filter server-side so the
        // whole board never crosses the wire just to keep the goal rows.
        let goal_mode = params.get("goal_mode").and_then(|v| v.as_bool());
        let principal = format!("user:{}", reader.live().user_id);
        let result = match limit {
            Some(limit) => store.list_tasks_filtered_bounded(status, agent_id, priority, goal_mode, limit,
                &principal, |assignee| !reader.hides(assignee)
            ).await,
            None => store.list_tasks_filtered(status, agent_id, priority, goal_mode).await
                .map(|rows| (rows, false)),
        };
        match result {
            Ok((rows, more_may_exist)) => {
                let rows = if limit.is_none() {
                    rows.into_iter().filter(|r| !reader.hides(&r.assigned_to)
                        && task_privacy::a2a_owner_allows(&self.home_dir, reader.live(), &r.id)
                    ).collect()
                } else { rows };
                // E8 reverse handoff: "在 <通道> 中開啟" — resolve from the
                // `/goal` entry point's stamped source conversation
                // (`source_channel`/`source_chat_id`, P5 write-back). No
                // message id is stamped at goal-creation time today (see
                // `channel_link.rs` module docs for the platforms this
                // still reaches without one), so this is always a
                // conversation-level link, never message-level. Only the
                // resolved URL (or nothing) crosses to the frontend — the
                // raw `chat_id` never does (project convention: internal
                // identifiers don't leak to the UI).
                let mut tasks: Vec<Value> = Vec::with_capacity(rows.len());
                for r in &rows {
                    let mut v = reader.task_json(r);
                    self.set_channel_fields(&reader, r, &mut v).await;
                    tasks.push(v);
                }
                self.set_goal_cost_fields(&store, &reader, &rows, &mut tasks)
                    .await;
                let mut response = json!({ "tasks": tasks });
                if limit.is_some() && more_may_exist {
                    response["more_may_exist"] = json!(true);
                }
                WsFrame::ok_response("", response)
            }
            Err(e) => WsFrame::error_response("", &format!("list tasks: {e}")),
        }
    }

    pub(crate) async fn handle_tasks_create(&self, params: Value, ctx: &UserContext) -> WsFrame {
        // v1.81 P1d: canonical target only; owner-only for a Personal one.
        let is_goal = params.get("kind").and_then(Value::as_str)
            .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("goal"));
        let raw_target = params.get(if is_goal { "agent_id" } else { "assigned_to" })
            .and_then(Value::as_str).unwrap_or("");
        if let Err(frame) = self.delegation_check(ctx, raw_target).await { return frame; }
        let target = raw_target.trim();
        let scheduled = params.get("schedule").is_some_and(|value| !value.is_null());
        let main_gate = if scheduled || (!is_goal && params.get("kind").and_then(Value::as_str)
            .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("discovery"))) {
            self.deny_main_for_non_admin(ctx, target).await
        } else {
            self.deny_main_unless_admitted(ctx, target, crate::on_behalf_of::access::MainUse::Assign).await
        };
        if let Err(frame) = main_gate { return frame; }
        if !ctx.is_admin() {
            if let Err(refusal) = crate::machine_employee::check_target(
                &self.home_dir, target, Some(&format!("user:{}", ctx.user_id)),
            ) {
                return WsFrame::error_response("", &refusal);
            }
        }
        if let Some(frame) = task_assignee_refusal(&self.home_dir, Some(target)) {
            if let Some(refusal) = crate::entry_gate::malformed_assignee_refusal(&self.home_dir, target) {
                return WsFrame::error_response("", &refusal.user_text("dashboard:task-create", None, "task-create"));
            }
            return frame;
        }
        match params.get("kind").and_then(Value::as_str).unwrap_or("task").trim().to_ascii_lowercase().as_str() {
            "discovery" => return self.handle_discovery_create(params, ctx).await,
            "goal" => return self.handle_tasks_goal_create(params, ctx).await,
            "" | "task" => {},
            _ => return WsFrame::error_response("", "unknown task kind"),
        }
        if params.get("kind").is_some_and(|value| !value.is_null() && !value.is_string()) {
            return WsFrame::error_response("", "kind must be a string");
        }
        // `schedule`: hand the task over later or on a repeat instead of now
        // (`assign_schedule`). The dispatcher already checked
        // `can_assign_to(assigned_to)`; every fire checks it again.
        if params.get("schedule").is_some_and(|s| !s.is_null()) {
            let agent = params.get("assigned_to").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            return self
                .handle_assign_schedule_create(crate::assign_schedule::AssignKind::Task, &agent, &params, ctx)
                .await;
        }
        let store = match self.task_store().await {
            Ok(s) => s,
            Err(f) => return f,
        };
        let title = params
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if title.is_empty() {
            return WsFrame::error_response("", "title is required");
        }
        // `assigned_to` is REQUIRED on this RPC: the dispatcher
        // (`dispatch_org.rs`, "tasks.create") refuses an empty value before
        // this handler runs, because the per-agent Operator check needs a
        // named target. (The empty-means-unassigned handling below only
        // matters for direct in-process callers.) An unassigned task is never
        // auto-dispatched: the heartbeat task-board pull and the goal-loop
        // driver both filter on a concrete assignee (Bug#4).
        let assigned_to = params
            .get("assigned_to")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let description = params
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let priority = params
            .get("priority")
            .and_then(|v| v.as_str())
            .unwrap_or("medium")
            .to_string();
        let tags = params
            .get("tags")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str())
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .unwrap_or_default();

        let mut row = TaskRow::new(
            uuid::Uuid::new_v4().to_string(),
            title.clone(),
            description,
            priority,
            assigned_to.clone(),
            if ctx.user_id.is_empty() {
                "system"
            } else {
                &ctx.user_id
            }
            .to_string(),
        );
        row.tags = tags;
        row.parent_task_id = params
            .get("parent_task_id")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        if let Some(parent) = row.parent_task_id.as_deref() {
            let live = match live_reader_context(&self.home_dir, ctx) {
                Ok(live) => live,
                Err(()) => return WsFrame::error_response("", PERMISSION_DENIED),
            };
            if !task_privacy::a2a_owner_allows(&self.home_dir, &live, parent) {
                return WsFrame::error_response("", PERMISSION_DENIED);
            }
        }
        // The person handing the work over: the authenticated account, never
        // a request field (the gateway admin token names nobody).
        row.on_behalf_of = crate::trigger_route::assign::principal_for_user(&ctx.user_id);
        row.created_via = row.on_behalf_of.as_ref().map(|_| "dashboard".to_string());

        if let Some(frame) = task_assignee_refusal(&self.home_dir, Some(&row.assigned_to)) {
            if let Some(refusal) = crate::entry_gate::malformed_assignee_refusal(&self.home_dir, &row.assigned_to) {
                return WsFrame::error_response("", &refusal.user_text("dashboard:task-create", None, "task-create"));
            }
            return frame;
        }
        if !row.assigned_to.is_empty()
            && let Err(refusal) = crate::entry_gate::check_task_assignee(&self.home_dir, &row.assigned_to) {
            return WsFrame::error_response("", &refusal.user_text("dashboard:task-create", None, "task-create"));
        }
        if let Err(e) = store.insert_task(&row).await {
            return WsFrame::error_response("", &format!("create task: {e}"));
        }

        // Record activity event
        let activity = ActivityRow {
            id: uuid::Uuid::new_v4().to_string(),
            event_type: "task_created".into(),
            agent_id: assigned_to,
            task_id: Some(row.id.clone()),
            summary: title,
            timestamp: Utc::now().to_rfc3339(),
            metadata: None,
        };
        let _ = store.append_activity(&activity).await;

        let task_json = task_row_to_json(&row);
        self.broadcast_event("task.created", task_json.clone())
            .await;
        self.broadcast_event("activity.new", activity_row_to_json(&activity))
            .await;
        self.emit_autopilot_event(crate::autopilot_engine::AutopilotEvent::TaskCreated {
            origin: crate::autopilot_engine::EventOrigin::gateway(),
            task: task_json.clone(),
        })
        .await;

        WsFrame::ok_response("", json!({ "task": task_json }))
    }

    pub(crate) async fn handle_tasks_update(&self, mut params: Value, ctx: &UserContext) -> WsFrame {
        let store = match self.task_store().await {
            Ok(s) => s,
            Err(f) => return f,
        };
        let task_id = params
            .get("task_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let task_id = task_id.as_str();
        if task_id.is_empty() {
            return WsFrame::error_response("", "task_id is required");
        }
        // A goal's run limit is fixed when it is created (and cleared when the
        // goal changes hands); say so instead of silently dropping it.
        if params.get("timeout_secs").is_some_and(|v| !v.is_null()) {
            return WsFrame::error_response("", "timeout_secs can only be set when a goal is created");
        }
        // HS4: enforce the caller is bound (Operator) to the task's agent before
        // any mutation. Resolving the agent from the task prevents an Employee
        // bound only to agent A from mutating agent B's tasks.
        // F5-D: the live identity and the task's audience apply as for
        // `tasks.goal_decide` — an update can decide a needs_human task.
        let mut live = match live_reader_context(&self.home_dir, ctx) {
            Ok(l) => l,
            Err(()) => return WsFrame::error_response("", PERMISSION_DENIED),
        };
        live.origin = ctx.origin;
        let ctx = &live;
        if !task_privacy::a2a_owner_allows(&self.home_dir, ctx, task_id) {
            return WsFrame::error_response("", PERMISSION_DENIED);
        }
        let references = params.get("parent_task_id").and_then(Value::as_str).into_iter()
            .chain(params.get("depends_on").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str));
        if references.filter(|id| !id.is_empty())
            .any(|id| !task_privacy::a2a_owner_allows(&self.home_dir, ctx, id)) {
            return WsFrame::error_response("", PERMISSION_DENIED);
        }
        let existing = store.get_task(task_id).await.ok().flatten();
        let owner_agent = existing.as_ref().map(|r| r.assigned_to.clone());
        if let Some(agent) = owner_agent.as_deref() {
            let direct = task_content_visible(&self.home_dir, ctx, task_id, agent)
                && ctx.has_agent_access(agent, AccessLevel::Operator);
            let creator = existing
                .as_ref()
                .is_some_and(|r| creator_may_manage(&self.home_dir, ctx, r));
            if !direct && !creator {
                return WsFrame::error_response("", PERMISSION_DENIED);
            }
        } else if !ctx.is_admin() {
            // Unknown task → only admins may probe; others get a generic denial.
            return WsFrame::error_response("", "permission denied");
        }
        // If re-assigning to a different agent, the caller must also be
        // allowed to hand that agent work: Operator on it, or a team grant
        // that derived Operator (`can_assign_to`, on the live identity).
        if let Some(dest) = params.get("assigned_to").and_then(|v| v.as_str()) {
            if let Some(frame) = task_assignee_refusal(&self.home_dir, Some(dest.trim())) {
                if let Some(refusal) = crate::entry_gate::malformed_assignee_refusal(&self.home_dir, dest.trim()) {
                    return WsFrame::error_response("", &refusal.user_text(
                        "dashboard:task-update", None, "task-update",
                    ));
                }
                return frame;
            }
            // v1.81 P1d: canonical destination; owner-only for a Personal one
            // (also reached in-process from `tasks.assign`).
            if let Err(frame) = self.delegation_check(ctx, dest).await { return frame; }
            if !dest.is_empty() {
                if let Err(frame) = self.deny_main_unless_admitted(ctx, dest,
                    crate::on_behalf_of::access::MainUse::Assign).await { return frame; }
            }
            if !dest.is_empty() && !ctx.can_assign_to(dest)
                && !self.main_assignment_admitted(ctx, dest).await {
                return WsFrame::error_response("", PERMISSION_DENIED);
            }
        }
        // Both the existing executor and the destination require assignment admission.
        if let Some(agent) = owner_agent.as_deref() {
            if let Err(frame) = self.deny_main_unless_admitted(ctx, agent, crate::on_behalf_of::access::MainUse::Assign).await { return frame; }
        }
        // HIGH-1 parity with the MCP layer: a depends_on rewire must reference
        // existing tasks only (fail-closed — the store validates shape+cycle,
        // existence is validated here at the RPC boundary). Accepts the stored
        // JSON-array-string form or a JSON array; normalized before update.
        if let Some(deps_val) = params.get("depends_on") {
            let deps: Vec<String> = match deps_val {
                Value::Array(a) => a
                    .iter()
                    .filter_map(|v| v.as_str())
                    .map(String::from)
                    .collect(),
                Value::String(s) => match serde_json::from_str::<Vec<String>>(s) {
                    Ok(d) => d,
                    Err(_) => {
                        return WsFrame::error_response(
                            "",
                            "depends_on must be a JSON array of task ids",
                        );
                    }
                },
                _ => {
                    return WsFrame::error_response(
                        "",
                        "depends_on must be a JSON array of task ids",
                    );
                }
            };
            for dep in &deps {
                match store.get_task(dep).await {
                    Ok(Some(_)) => {}
                    Ok(None) => {
                        return WsFrame::error_response(
                            "",
                            &format!("depends_on task not found: {dep}"),
                        );
                    }
                    Err(e) => {
                        return WsFrame::error_response("", &format!("validate depends_on: {e}"));
                    }
                }
            }
            let deps_json = serde_json::to_string(&deps).unwrap_or_else(|_| "[]".into());
            params["depends_on"] = Value::String(deps_json);
        }
        // Capture previous status for TaskStatusChanged event emission.
        let prev_status = existing.map(|r| r.status);
        if let Some(dest) = params.get("assigned_to").and_then(Value::as_str).map(str::trim) {
            if let Some(frame) = task_reassignment_refusal(
                &self.home_dir, owner_agent.as_deref().unwrap_or(""), dest,
            ) {
                return frame;
            }
        }
        match store.update_task(task_id, &params).await {
            Ok(Some(row)) => {
                let task_json = task_row_to_json(&row);
                self.broadcast_event("task.updated", task_json.clone())
                    .await;
                self.emit_autopilot_event(crate::autopilot_engine::AutopilotEvent::TaskUpdated {
                    origin: crate::autopilot_engine::EventOrigin::gateway(),
                    task: task_json.clone(),
                })
                .await;

                // Emit TaskStatusChanged when status actually changed.
                if let (Some(prev), Some(new_status)) = (
                    prev_status.as_deref(),
                    params.get("status").and_then(|v| v.as_str()),
                ) {
                    if prev != new_status {
                        self.emit_autopilot_event(
                            crate::autopilot_engine::AutopilotEvent::TaskStatusChanged {
                                origin: crate::autopilot_engine::EventOrigin::gateway(),
                                task_id: task_id.to_string(),
                                from: prev.to_string(),
                                to: new_status.to_string(),
                                task: task_json.clone(),
                            },
                        )
                        .await;
                    }
                }

                // If status changed to done/blocked, record activity
                if let Some(status) = params.get("status").and_then(|v| v.as_str()) {
                    let event_type = match status {
                        "done" => "task_completed",
                        "blocked" => "task_blocked",
                        _ => "",
                    };
                    if !event_type.is_empty() {
                        let activity = ActivityRow {
                            id: uuid::Uuid::new_v4().to_string(),
                            event_type: event_type.into(),
                            agent_id: row.assigned_to.clone(),
                            task_id: Some(task_id.to_string()),
                            summary: row.title.clone(),
                            timestamp: Utc::now().to_rfc3339(),
                            metadata: None,
                        };
                        let _ = store.append_activity(&activity).await;
                        self.broadcast_event("activity.new", activity_row_to_json(&activity))
                            .await;
                    }

                    // ── S1 (PORTICO): subgoal closed ⇒ auto-revoke caps ──
                    // A completed task IS a closed subgoal. Revoke every
                    // capability granted under this task_id so no handle
                    // survives its purpose (post-closure reuse denied).
                    if status == "done" {
                        match crate::capability::CapabilityBroker::open(&self.home_dir) {
                            Ok(caps) => match caps.close_scope(task_id).await {
                                Ok(n) if n > 0 => {
                                    tracing::info!(
                                        task_id,
                                        revoked = n,
                                        "task done — capabilities auto-revoked"
                                    );
                                }
                                Ok(_) => {}
                                Err(e) => {
                                    tracing::warn!(task_id, error = %e, "close_scope on task done failed");
                                }
                            },
                            Err(e) => {
                                tracing::warn!(task_id, error = %e, "open capability store for close_scope failed");
                            }
                        }
                    }
                }

                // H1 (unified decision hand-off, 07-unified-decision-design.md
                // §6): a dashboard decision on a needs_human goal task (the
                // Inbox / task board "等你決定" resolution, wired through this
                // generic RPC) must retire the channel card the same way a
                // channel button press does. Only the three legal goal-loop
                // outcomes count as a settled decision (`goal_task_settle_verb`,
                // fail-closed); any other status change out of needs_human is
                // left uncollapsed rather than guessed at. Fire-and-forget:
                // cosmetic, must never delay or fail a decision already
                // durable in the task store.
                if prev_status.as_deref() == Some("needs_human") {
                    if let Some(new_status) = params.get("status").and_then(|v| v.as_str()) {
                        if let Some(verb) = goal_task_settle_verb(new_status) {
                            let decider_name = self.user_display_name(&ctx.user_id).await;
                            crate::goal_notify::spawn_dashboard_collapse(
                                self.home_dir.clone(),
                                task_id.to_string(),
                                row.title.clone(),
                                row.assigned_to.clone(),
                                decider_name,
                                verb,
                            );
                        }
                    }
                }

                // The caller's copy goes through the same reader gate as a
                // list row: an operator outside the task's audience gets
                // the board card only.
                let reply = match TaskReader::new(&self.home_dir, ctx) {
                    Ok(reader) => reader.task_json(&row),
                    Err(_) => restricted_task_json(&task_json),
                };
                WsFrame::ok_response("", json!({ "task": reply }))
            }
            Ok(None) => WsFrame::error_response("", &format!("Task not found: {task_id}")),
            Err(e) => WsFrame::error_response("", &format!("update task: {e}")),
        }
    }

    pub(crate) async fn handle_tasks_remove(&self, params: Value, ctx: &UserContext) -> WsFrame {
        let store = match self.task_store().await {
            Ok(s) => s,
            Err(f) => return f,
        };
        let task_id = params.get("task_id").and_then(|v| v.as_str()).unwrap_or("");
        if task_id.is_empty() {
            return WsFrame::error_response("", "task_id is required");
        }
        // HS4: resolve the task's agent and require Operator binding before removal.
        // F5-D: live identity and the task's audience, as for goal_decide.
        let live = match live_reader_context(&self.home_dir, ctx) {
            Ok(l) => l,
            Err(()) => return WsFrame::error_response("", PERMISSION_DENIED),
        };
        let ctx = &live;
        if !task_privacy::a2a_owner_allows(&self.home_dir, ctx, task_id) {
            return WsFrame::error_response("", PERMISSION_DENIED);
        }
        let origin_proof = match store.get_task(task_id).await.ok().flatten() {
            Some(row) => {
                let direct = ctx.has_agent_access(&row.assigned_to, AccessLevel::Operator)
                    && task_content_visible(&self.home_dir, ctx, task_id, &row.assigned_to);
                if !direct && !creator_may_manage(&self.home_dir, ctx, &row) {
                    return WsFrame::error_response("", PERMISSION_DENIED);
                }
                row.source_origin_proof
            }
            None if !ctx.is_admin() => {
                return WsFrame::error_response("", "permission denied");
            }
            None => None,
        };
        match store.remove_task(task_id).await {
            Ok(true) => {
                // The goal's gateway origin proof goes with it; queued copies
                // of its pushes are then refused at delivery.
                crate::recipient_guard::origin::forget_async(&self.home_dir, origin_proof.into_iter().collect()).await;
                self.broadcast_event("task.removed", json!({ "task_id": task_id }))
                    .await;
                WsFrame::ok_response("", json!({ "success": true }))
            }
            Ok(false) => WsFrame::error_response("", &format!("Task not found: {task_id}")),
            Err(e) => WsFrame::error_response("", &format!("remove task: {e}")),
        }
    }

    pub(crate) async fn handle_tasks_assign(&self, params: Value, ctx: &UserContext) -> WsFrame {
        let task_id = params.get("task_id").and_then(|v| v.as_str()).unwrap_or("");
        let agent_id = params
            .get("agent_id")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if task_id.is_empty() || agent_id.is_empty() {
            return WsFrame::error_response("", "task_id and agent_id are required");
        }
        // L1: dead `update` binding removed. Authorization (source + destination
        // agent binding) is enforced by `handle_tasks_update`.
        self.handle_tasks_update(json!({ "task_id": task_id, "assigned_to": agent_id }), ctx)
            .await
    }

    // ── I-3b: task list operations (archive / pin / rename) ─────
    // Thin wrappers over `handle_tasks_update`, same delegation pattern as
    // `handle_tasks_assign` above — HS4 authorization (Operator bound to the
    // task's owning agent) is enforced once, inside `handle_tasks_update`,
    // so these convenience RPCs don't duplicate the ACL walk. `TaskStore::
    // update_task` accepts `archived`/`pinned` as JSON booleans (see its
    // `fields.get("archived").and_then(|v| v.as_bool())` handling).

    pub(crate) async fn handle_tasks_archive(&self, params: Value, ctx: &UserContext) -> WsFrame {
        let task_id = params.get("task_id").and_then(|v| v.as_str()).unwrap_or("");
        if task_id.is_empty() {
            return WsFrame::error_response("", "task_id is required");
        }
        self.handle_tasks_update(json!({ "task_id": task_id, "archived": true }), ctx)
            .await
    }

    pub(crate) async fn handle_tasks_unarchive(&self, params: Value, ctx: &UserContext) -> WsFrame {
        let task_id = params.get("task_id").and_then(|v| v.as_str()).unwrap_or("");
        if task_id.is_empty() {
            return WsFrame::error_response("", "task_id is required");
        }
        self.handle_tasks_update(json!({ "task_id": task_id, "archived": false }), ctx)
            .await
    }

    pub(crate) async fn handle_tasks_pin(&self, params: Value, ctx: &UserContext) -> WsFrame {
        let task_id = params.get("task_id").and_then(|v| v.as_str()).unwrap_or("");
        if task_id.is_empty() {
            return WsFrame::error_response("", "task_id is required");
        }
        self.handle_tasks_update(json!({ "task_id": task_id, "pinned": true }), ctx)
            .await
    }

    pub(crate) async fn handle_tasks_unpin(&self, params: Value, ctx: &UserContext) -> WsFrame {
        let task_id = params.get("task_id").and_then(|v| v.as_str()).unwrap_or("");
        if task_id.is_empty() {
            return WsFrame::error_response("", "task_id is required");
        }
        self.handle_tasks_update(json!({ "task_id": task_id, "pinned": false }), ctx)
            .await
    }

    pub(crate) async fn handle_tasks_rename(&self, params: Value, ctx: &UserContext) -> WsFrame {
        let task_id = params.get("task_id").and_then(|v| v.as_str()).unwrap_or("");
        if task_id.is_empty() {
            return WsFrame::error_response("", "task_id is required");
        }
        let title = params
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if title.is_empty() {
            return WsFrame::error_response("", "title is required");
        }
        self.handle_tasks_update(json!({ "task_id": task_id, "title": title }), ctx)
            .await
    }

    /// I-3b: paginated task listing with a total count — same per-row
    /// enrichment (`channel`/`channel_link`) as `handle_tasks_list`, plus
    /// the `archived`/`pinned` fields that `task_row_to_json` doesn't carry
    /// (left untouched deliberately; this endpoint merges them in locally
    /// rather than editing that shared helper).
    pub(crate) async fn handle_tasks_list_page(
        &self,
        params: Value,
        ctx: &UserContext,
    ) -> WsFrame {
        let store = match self.task_store().await {
            Ok(s) => s,
            Err(f) => return f,
        };
        let status = params.get("status").and_then(|v| v.as_str());
        let agent_id = params.get("agent_id").and_then(|v| v.as_str());
        if assigned_by_me(&params) {
            return self.handle_tasks_list_mine(&store, params.clone(), ctx).await;
        }
        let reader = match self.task_board_reader(ctx, agent_id) {
            Ok(r) => r,
            Err(f) => return f,
        };
        let priority = params.get("priority").and_then(|v| v.as_str());
        let goal_mode = params.get("goal_mode").and_then(|v| v.as_bool());
        let archived = params.get("archived").and_then(|v| v.as_bool());
        let limit = params.get("limit").and_then(|v| v.as_i64()).unwrap_or(50);
        let offset = params.get("offset").and_then(|v| v.as_i64()).unwrap_or(0);
        match store
            .list_tasks_page_hiding(
                status, agent_id, priority, goal_mode, archived, limit, offset,
                Some(&format!("user:{}", reader.live().user_id)), reader.hidden(),
            )
            .await
        {
            Ok((mut rows, total)) => { rows.retain(|r| !reader.hides(&r.assigned_to));
                let mut tasks: Vec<Value> = Vec::with_capacity(rows.len());
                for r in &rows {
                    let mut v = reader.task_json(r);
                    v["archived"] = json!(r.archived);
                    v["pinned"] = json!(r.pinned);
                    self.set_channel_fields(&reader, r, &mut v).await;
                    tasks.push(v);
                }
                self.set_goal_cost_fields(&store, &reader, &rows, &mut tasks)
                    .await;
                WsFrame::ok_response(
                    "",
                    json!({ "tasks": tasks, "total": total, "limit": limit, "offset": offset }),
                )
            }
            Err(e) => WsFrame::error_response("", &format!("list tasks page: {e}")),
        }
    }
}

/// `tasks.list_page { on_behalf_of: "me" }`: the tasks the caller handed
/// over. Only the literal `"me"` means anything; any other value (another
/// account's id included) is ignored and the call is an ordinary listing.
pub(crate) fn assigned_by_me(params: &Value) -> bool {
    params.get("on_behalf_of").and_then(Value::as_str) == Some("me")
}

impl MethodHandler {
    /// The "assigned by me" page: rows whose `on_behalf_of` is the caller's
    /// own principal (taken from the live identity, never from params),
    /// optionally narrowed to one employee. Content follows
    /// [`TaskReader::can_read_row`].
    async fn handle_tasks_list_mine(&self, store: &TaskStore, params: Value, ctx: &UserContext) -> WsFrame {
        let reader = match TaskReader::new(&self.home_dir, ctx) {
            Ok(r) => r.admit_scope(params.get("agent_id").and_then(Value::as_str).filter(|a| !a.is_empty())),
            Err(f) => return f,
        };
        let Some(principal) = crate::trigger_route::assign::principal_for_user(&reader.live().user_id) else {
            return WsFrame::ok_response("", json!({ "tasks": [], "total": 0, "limit": 0, "offset": 0 }));
        };
        let status = params.get("status").and_then(|v| v.as_str());
        let agent_id = params.get("agent_id").and_then(|v| v.as_str()).filter(|a| !a.is_empty());
        let goal_mode = params.get("goal_mode").and_then(|v| v.as_bool());
        let archived = params.get("archived").and_then(|v| v.as_bool());
        let limit = params.get("limit").and_then(|v| v.as_i64()).unwrap_or(50);
        let offset = params.get("offset").and_then(|v| v.as_i64()).unwrap_or(0);
        match store
            .list_principal_page_hiding(&principal, status, agent_id, goal_mode, archived, limit, offset, reader.hidden())
            .await
        {
            Ok((mut rows, total)) => { rows.retain(|r| !reader.hides(&r.assigned_to));
                let mut tasks: Vec<Value> = Vec::with_capacity(rows.len());
                for r in &rows {
                    let mut v = reader.task_json(r);
                    v["source_chat_session"] = json!(my_task_source_session(
                        &self.home_dir, r, &reader.live().user_id, reader.can_read_row(r),
                    ));
                    v["archived"] = json!(r.archived);
                    v["pinned"] = json!(r.pinned);
                    self.set_channel_fields(&reader, r, &mut v).await;
                    tasks.push(v);
                }
                self.set_goal_cost_fields(&store, &reader, &rows, &mut tasks)
                    .await;
                WsFrame::ok_response(
                    "",
                    json!({ "tasks": tasks, "total": total, "limit": limit, "offset": offset }),
                )
            }
            Err(e) => WsFrame::error_response("", &format!("list tasks page: {e}")),
        }
    }
}

/// A Manager who handed a task to a report's employee (`tasks.create` with
/// a team grant) may keep managing that task — update it, reassign it within
/// what they may assign to, cancel or remove it — while they may still
/// assign to its employee (`UserContext::can_assign_to` on the live
/// identity) and the task's audience admits them. Tasks they did not create
/// still need direct Operator. `created_by` is written by the gateway from
/// the caller's own id, never from request input.
fn creator_may_manage(home: &std::path::Path, live: &UserContext, row: &TaskRow) -> bool {
    !live.user_id.is_empty()
        && live.user_id != "system"
        && row.created_by == live.user_id
        && live.can_assign_to(&row.assigned_to)
        && task_audience_allows(home, live, &row.id)
}

#[cfg(test)]
mod live_assignee_tests {
    use super::*;

    fn employee(home: &std::path::Path, id: &str, status: &str) {
        let dir = home.join("agents").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent.toml"),
            format!("[agent]\nname = '{id}'\nstatus = '{status}'\n[model]\npreferred = 'claude-sonnet-4-6'\n")).unwrap();
    }

    fn assert_ok(frame: WsFrame) {
        assert!(matches!(frame, WsFrame::Response { ok: true, .. }), "{frame:?}");
    }

    fn assert_unavailable(frame: WsFrame) {
        match frame {
            WsFrame::Response { ok: false, error: Some(error), .. } => {
                assert_eq!(error["code"], duduclaw_core::agent_seats::TASK_ASSIGNEE_ERROR_CODE);
                assert_eq!(error["message"], duduclaw_core::agent_seats::TASK_ASSIGNEE_ERROR_MESSAGE);
            }
            other => panic!("expected assignee refusal, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn goal_create_checks_agent_id_even_with_a_different_live_assigned_to() {
        let home = tempfile::tempdir().unwrap();
        let handler = MethodHandler::new(home.path().to_path_buf()).await;
        let store = Arc::new(TaskStore::open(home.path()).unwrap());
        handler.set_task_store(store.clone()).await;
        let ctx = UserContext::admin_fallback();
        employee(home.path(), "live", "active");
        employee(home.path(), "archived", "archived");
        assert_unavailable(handler.handle_tasks_create(json!({
            "kind": "goal", "agent_id": "archived", "assigned_to": "live",
            "description": "must not write"
        }), &ctx).await);
        assert_unavailable(handler.handle_tasks_goal_create(json!({
            "agent_id": "archived", "description": "must not write"
        }), &ctx).await);
        assert!(store.list_tasks(None, None, None).await.unwrap().is_empty());
        assert_ok(handler.handle_tasks_create(json!({
            "kind": "goal", "agent_id": "live", "assigned_to": "archived",
            "description": "工作"
        }), &ctx).await);
        let rows = store.list_tasks(None, None, None).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].assigned_to, "live");
    }

    #[tokio::test]
    async fn create_checks_live_assignee_and_keeps_unassigned_tasks() {
        let home = tempfile::tempdir().unwrap();
        let handler = MethodHandler::new(home.path().to_path_buf()).await;
        handler.set_task_store(Arc::new(TaskStore::open(home.path()).unwrap())).await;
        let ctx = UserContext::admin_fallback();
        employee(home.path(), "live", "active");
        employee(home.path(), "deleted", "deleted");
        employee(home.path(), "archived", "archived");
        for id in ["live", ""] {
            assert_ok(handler.handle_tasks_create(json!({"title": "工作", "assigned_to": id}), &ctx).await);
        }
        for id in ["deleted", "archived", "unknown"] {
            assert_unavailable(handler.handle_tasks_create(json!({"title": "工作", "assigned_to": id}), &ctx).await);
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn reassignment_entry_gate_matrix() {
        use crate::channel_reply::entry_gate_test_helpers::owned_channel;
        use duduclaw_core::types::RuntimeType;
        for malformed in [false, true] {
            let (home, _reply, _runtime, calls) = owned_channel(RuntimeType::Codex).await;
            let handler = MethodHandler::new(home.path().to_path_buf()).await;
            let store = Arc::new(TaskStore::open(home.path()).unwrap());
            handler.set_task_store(store.clone()).await;
            let ctx = UserContext::admin_fallback();
            let path = home.path().join("agents/worker/agent.toml");
            let healthy = std::fs::read_to_string(&path).unwrap();
            std::fs::write(&path, if malformed { "[model".to_string() }
                else { healthy.replace("provider='codex'", "provider='grok'") }).unwrap();
            for (id, owner) in [("to", "main"), ("away", "worker"), ("unassign", "worker"), ("same", "worker")] {
                store.insert_task(&TaskRow::new(id.into(), "work".into(), String::new(),
                    "medium".into(), owner.into(), "system".into())).await.unwrap();
            }
            let before = task_row_to_json(&store.get_task("to").await.unwrap().unwrap());
            for assign_rpc in [false, true] {
                let frame = if assign_rpc {
                    handler.handle_tasks_assign(json!({"task_id":"to", "agent_id":"worker"}), &ctx).await
                } else {
                    handler.handle_tasks_update(json!({"task_id":"to", "assigned_to":"worker", "description":"must not write"}), &ctx).await
                };
                match frame {
                    WsFrame::Response { ok: false, error: Some(error), .. } => {
                        assert!(error.as_str().unwrap().contains(
                            if malformed { "agent_config_unreadable" } else { "model_provider_mismatch" }
                        ), "{error}");
                    }
                    other => panic!("expected refusal: {other:?}"),
                }
                assert_eq!(task_row_to_json(&store.get_task("to").await.unwrap().unwrap()), before);
            }
            for (id, dest) in [("away", "main"), ("unassign", ""), ("same", "worker")] {
                let before = task_row_to_json(&store.get_task(id).await.unwrap().unwrap());
                let frame = handler.handle_tasks_update(json!({"task_id":id, "assigned_to":dest, "description":"edited"}), &ctx).await;
                if id == "same" && malformed {
                    match frame {
                        WsFrame::Response { ok: false, error: Some(error), .. } => {
                            assert!(error.as_str().unwrap().contains("agent_config_unreadable"), "{error}");
                        }
                        other => panic!("expected refusal: {other:?}"),
                    }
                    assert_eq!(task_row_to_json(&store.get_task(id).await.unwrap().unwrap()), before);
                    continue;
                }
                // HEAD permits an empty destination, after its delegation check.
                assert_ok(frame);
                let saved = store.get_task(id).await.unwrap().unwrap();
                assert_eq!(saved.assigned_to, dest);
                assert_eq!(saved.description, "edited");
            }
            std::fs::write(path, healthy).unwrap();
            assert_ok(handler.handle_tasks_update(json!({
                "task_id":"same", "assigned_to":"worker", "description":"healthy edit"
            }), &ctx).await);
            let saved = store.get_task("same").await.unwrap().unwrap();
            assert_eq!(saved.assigned_to, "worker");
            assert_eq!(saved.description, "healthy edit");
            // Canonical-id validation must still see the original, untrimmed value.
            for dest in [" worker ", " "] {
                let before = task_row_to_json(&store.get_task("to").await.unwrap().unwrap());
                let frame = handler.handle_tasks_update(json!({
                    "task_id":"to", "assigned_to":dest, "description":"must not write"
                }), &ctx).await;
                assert!(matches!(frame, WsFrame::Response { ok: false, .. }), "{frame:?}");
                assert_eq!(task_row_to_json(&store.get_task("to").await.unwrap().unwrap()), before);
            }
            assert_ok(handler.handle_tasks_assign(json!({"task_id":"to", "agent_id":"worker"}), &ctx).await);
            assert_eq!(store.get_task("to").await.unwrap().unwrap().assigned_to, "worker");
            assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        }
    }

    #[tokio::test]
    async fn update_rejects_deleted_destination_but_allows_other_edits() {
        let home = tempfile::tempdir().unwrap();
        let handler = MethodHandler::new(home.path().to_path_buf()).await;
        let store = Arc::new(TaskStore::open(home.path()).unwrap());
        handler.set_task_store(store.clone()).await;
        let ctx = UserContext::admin_fallback();
        employee(home.path(), "deleted", "deleted");
        let row = TaskRow::new("old".into(), "工作".into(), String::new(),
            "medium".into(), "deleted".into(), "system".into());
        store.insert_task(&row).await.unwrap();
        assert_unavailable(handler.handle_tasks_update(json!({
            "task_id": "old", "assigned_to": "deleted", "description": "must not write"
        }), &ctx).await);
        assert_eq!(store.get_task("old").await.unwrap().unwrap().description, "");
        assert_ok(handler.handle_tasks_update(json!({"task_id": "old", "description": "仍可編輯"}), &ctx).await);
        let saved = store.get_task("old").await.unwrap().unwrap();
        assert_eq!(saved.assigned_to, "deleted");
        assert_eq!(saved.description, "仍可編輯");
    }
}

#[cfg(test)]
mod main_assignment_tests {
    use super::*;

    fn error(frame: WsFrame) -> String {
        match frame {
            WsFrame::Response { ok: false, error: Some(error), .. } => error.as_str().unwrap().into(),
            other => panic!("expected refusal: {other:?}"),
        }
    }

    #[tokio::test]
    async fn listed_employee_can_create_main_work_but_cannot_schedule_it() {
        let home = tempfile::tempdir().unwrap();
        crate::trigger_route::tests::write_agent(&home.path().join("agents"), "main", "Main", "@main", "main",
            "[capabilities]\nallowed_tools = ['Read']\ndenied_tools = ['Bash']\n");
        std::fs::write(home.path().join("config.toml"), "[general]\ndefault_agent = 'main'\n").unwrap();
        let db = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
        let admin = db.create_user("admin@test.local", "Admin", "TeamPass-12345", duduclaw_auth::UserRole::Admin).unwrap();
        let employee = db.create_user("emp@test.local", "Employee", "TeamPass-12345", duduclaw_auth::UserRole::Employee).unwrap();
        let mut ctx = db.live_user_context(&employee.id).unwrap().unwrap();
        ctx.origin = duduclaw_auth::acl::ContextOrigin::DashboardSession;
        let handler = MethodHandler::new(home.path().to_path_buf()).await;
        crate::team_edition::record(home.path(), duduclaw_core::EditionProfile::Enterprise);
        handler.registry.write().await.scan().await.unwrap();
        let store = Arc::new(TaskStore::open(home.path()).unwrap());
        handler.set_task_store(store.clone()).await;
        let params = json!({"title":"work", "assigned_to":"main"});
        assert_eq!(error(handler.handle_tasks_create(params.clone(), &ctx).await), "主代理僅管理員可以使用。");
        db.set_main_agent_users(&admin.id, &[employee.id.clone()], true).unwrap();
        assert_eq!(error(handler.handle_tasks_create(params.clone(), &ctx).await), crate::on_behalf_of::access::MAIN_TURN_REFUSAL);
        {
            let _list = crate::on_behalf_of::access::test_list_in_effect_for(home.path());
            assert!(handler.main_assignment_admitted(&ctx, "main").await);
            assert!(matches!(handler.handle_tasks_create(params.clone(), &ctx).await, WsFrame::Response { ok: true, .. }));
            for schedule in ["0 9 * * *", "2099-01-01T09:00:00Z"] {
                let mut scheduled = params.clone();
                scheduled["schedule"] = json!(schedule);
                assert_eq!(error(handler.handle_tasks_create(scheduled, &ctx).await), "主代理僅管理員可以使用。");
                assert_eq!(error(handler.handle_tasks_goal_create(json!({
                    "agent_id":"main", "description":"work", "schedule":schedule
                }), &ctx).await), "主代理僅管理員可以使用。");
            }
            let rows = store.list_tasks(None, None, None).await.unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].on_behalf_of, Some(format!("user:{}", employee.id)));
            crate::trigger_route::tests::write_agent(&home.path().join("agents"), "main", "Main", "@main", "main",
                "[capabilities]\nallowed_tools = ['Read', 'Bash']\n");
            handler.registry.write().await.scan().await.unwrap();
            // Tool names do not replace the protected-mode requirement.
            assert!(matches!(handler.handle_tasks_create(params.clone(), &ctx).await, WsFrame::Response { ok: true, .. }));
            assert!(matches!(handler.handle_tasks_create(params.clone(), &db.live_user_context(&admin.id).unwrap().unwrap()).await,
                WsFrame::Response { ok: true, .. }));
            db.set_main_agent_users(&admin.id, &[], true).unwrap();
            assert_eq!(error(handler.handle_tasks_create(params.clone(), &ctx).await), "主代理僅管理員可以使用。");
        }
        db.set_main_agent_users(&admin.id, &[employee.id.clone()], true).unwrap();
        assert!(!handler.main_assignment_admitted(&ctx, "main").await);
        assert_eq!(error(handler.handle_tasks_create(params, &ctx).await), crate::on_behalf_of::access::MAIN_TURN_REFUSAL);
    }

    #[tokio::test]
    async fn listed_member_key_cannot_create_main_work() {
        let home = tempfile::tempdir().unwrap();
        crate::trigger_route::tests::write_agent(&home.path().join("agents"), "main", "Main", "@main", "main",
            "[capabilities]\nallowed_tools = ['Read']\ndenied_tools = ['Bash']\n");
        std::fs::write(home.path().join("config.toml"), "[general]\ndefault_agent = 'main'\n").unwrap();
        let db = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
        let admin = db.create_user("admin@test.local", "Admin", "TeamPass-12345", duduclaw_auth::UserRole::Admin).unwrap();
        let employee = db.create_user("emp@test.local", "Employee", "TeamPass-12345", duduclaw_auth::UserRole::Employee).unwrap();
        db.set_main_agent_users(&admin.id, &[employee.id.clone()], true).unwrap();
        let handler = MethodHandler::new(home.path().to_path_buf()).await;
        crate::team_edition::record(home.path(), duduclaw_core::EditionProfile::Enterprise);
        handler.registry.write().await.scan().await.unwrap();
        let store = Arc::new(TaskStore::open(home.path()).unwrap());
        handler.set_task_store(store.clone()).await;
        let _list = crate::on_behalf_of::access::test_list_in_effect_for(home.path());
        // Neither refreshing account authority nor a conflicting origin may
        // promote a member key to dashboard list admission.
        for user_id in [&employee.id, &admin.id] {
            for (origin, member_key_id) in [
                (duduclaw_auth::acl::ContextOrigin::MemberKey, Some("member-key".to_string())),
                (duduclaw_auth::acl::ContextOrigin::MemberKey, None),
                (duduclaw_auth::acl::ContextOrigin::DashboardSession, Some("member-key".to_string())),
            ] {
                let mut ctx = db.live_user_context(user_id).unwrap().unwrap();
                ctx.origin = origin;
                ctx.member_key_id = member_key_id;
                assert!(!handler.main_assignment_admitted(&ctx, "main").await);
                assert_eq!(error(handler.handle_tasks_create(json!({
                    "title":"work", "assigned_to":"main"
                }), &ctx).await), "主代理僅管理員可以使用。");
            }
        }
        assert!(store.list_tasks(None, None, None).await.unwrap().is_empty());
    }
}

// Source references are private conversation data, even for administrators.
fn my_task_source_session(home: &std::path::Path, task: &TaskRow, user: &str, readable: bool) -> Option<String> {
    if !readable { return None; }
    let proof = crate::recipient_guard::origin::verify_webchat_goal(home, task).ok()?;
    (proof.user_id == user).then_some(proof.session)
}

#[cfg(test)]
mod my_task_source_tests {
    use super::*;

    #[tokio::test]
    async fn source_session_requires_live_proof_owner_and_content_access() {
        let f = crate::scheduled_webchat::tests::fixture("sales").await;
        let mut task = TaskRow::new("goal".into(), "Goal".into(), "Work".into(),
            "medium".into(), "sales".into(), "test".into());
        task.source_channel = Some("webchat".into());
        task.source_chat_id = Some(f.session.clone());
        task.source_origin_proof = Some(f.proof.clone());
        task.on_behalf_of = Some(format!("user:{}", f.user));
        assert_eq!(my_task_source_session(f.home.path(), &task, &f.user, true), Some(f.session.clone()));
        assert_eq!(my_task_source_session(f.home.path(), &task, "other", true), None);
        assert_eq!(my_task_source_session(f.home.path(), &task, &f.user, false), None);
        task.source_origin_proof = None;
        assert_eq!(my_task_source_session(f.home.path(), &task, &f.user, true), None);
        task.source_origin_proof = Some(f.proof.clone());
        task.source_chat_id = Some("webchat:visitor".into());
        assert_eq!(my_task_source_session(f.home.path(), &task, &f.user, true), None);
    }
}
