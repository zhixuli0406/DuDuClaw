//! Split out of the pre-split `handlers.rs` (P12b). Pure movement.

#[allow(unused_imports)]
use super::*;
use duduclaw_core::company_timezone;

impl MethodHandler {
    // ── Cron ────────────────────────────────────────────────

    /// Return a reference to the injected cron store, or an error frame if
    /// the gateway has not finished initializing the store yet.
    pub(crate) async fn cron_store(&self) -> Result<Arc<CronStore>, WsFrame> {
        match self.cron_store.read().await.as_ref() {
            Some(store) => Ok(store.clone()),
            None => Err(WsFrame::error_response(
                "",
                "Cron store not initialized yet — retry in a moment",
            )),
        }
    }

    /// Serialize a `CronTaskRow` into the JSON shape the dashboard expects.
    pub(crate) fn cron_row_to_json(row: &CronTaskRow) -> Value {
        json!({
            "id": row.id,
            "name": row.name,
            "agent_id": row.agent_id,
            "cron": row.cron,
            // Alias kept for legacy dashboard clients that read `schedule`.
            "schedule": row.cron,
            "task": row.task,
            "enabled": row.enabled,
            "created_at": row.created_at,
            "updated_at": row.updated_at,
            "last_run_at": row.last_run_at,
            "next_run": crate::cron_scheduler::next_run(row, Utc::now()).map(|at| at.to_rfc3339()),
            "last_status": row.last_status,
            "skip_reason": row.skip_reason(),
            "last_delivery_status": row.last_delivery_status,
            "last_delivery_reason": row.last_delivery_reason,
            "last_error": row.last_error,
            "run_count": row.run_count,
            "failure_count": row.failure_count,
            "notify_channel": row.notify_channel,
            "notify_chat_id": row.notify_chat_id,
            "notify_thread_id": row.notify_thread_id,
            "cron_timezone": row.cron_timezone,
            // G3 event-trigger fields.
            "trigger_kind": row.trigger_kind,
            "condition_script": row.condition_script,
            "condition_state": row.condition_state,
            "watch_command": row.watch_command,
        })
    }

    #[cfg(test)]
    pub(crate) async fn handle_cron_list(&self) -> WsFrame {
        self.handle_cron_list_for_user(None).await
    }

    /// Attach persistent queue state and timestamps (`enqueued_at`,
    /// `started_at`, `finished_at`, `queue_position`, `deferred_secs`,
    /// `queue_state`, `queue_substatus`) onto a serialized cron task row.
    pub(super) fn attach_queue_fields(
        value: &mut Value,
        active: Option<&crate::cron_store::TaskQueueSnapshot>,
        latest: Option<&crate::cron_store::QueuedRunRow>,
    ) {
        let unix_iso = |ts: i64| {
            chrono::DateTime::<Utc>::from_timestamp(ts, 0).map(|dt| dt.to_rfc3339())
        };
        if let Some(snap) = active {
            value["queue_run_id"] = json!(snap.run_id);
            value["queue_state"] = json!(snap.status.as_str());
            value["queue_status"] = json!(snap.status.as_str());
            value["queue_substatus"] = Value::Null;
            value["enqueued_at"] = json!(unix_iso(snap.enqueued_at));
            value["started_at"] = json!(snap.started_at.and_then(unix_iso));
            value["finished_at"] = Value::Null;
            value["queue_position"] = json!(snap.queue_position);
            value["deferred_secs"] = json!(snap.deferred_secs);
            return;
        }
        if let Some(row) = latest {
            let state_label = if row.status == crate::cron_store::QueueRunStatus::Failed
                && row.substatus == Some(crate::cron_store::QueueRunSubstatus::InterruptedByRestart)
            {
                crate::cron_store::ERROR_INTERRUPTED_BY_RESTART
            } else {
                row.status.as_str()
            };
            value["queue_run_id"] = json!(row.id);
            value["queue_state"] = json!(state_label);
            value["queue_status"] = json!(row.status.as_str());
            value["queue_substatus"] = json!(row.substatus.map(|s| s.as_str()));
            value["enqueued_at"] = json!(unix_iso(row.enqueued_at));
            value["started_at"] = json!(row.started_at.and_then(unix_iso));
            value["finished_at"] = json!(row.finished_at.and_then(unix_iso));
            value["queue_position"] = Value::Null;
            value["deferred_secs"] = Value::Null;
        }
    }

    pub(super) async fn handle_cron_list_for_user(&self, user: Option<&str>) -> WsFrame {
        let store = match self.cron_store().await {
            Ok(s) => s,
            Err(f) => return f,
        };
        match store.list_all().await {
            Ok(rows) => {
                let now_unix = Utc::now().timestamp();
                let queue_summary = store
                    .active_queue_summary(now_unix)
                    .await
                    .unwrap_or_default();
                let cron_cfg = crate::cron_config::CronConfig::from_home(&self.home_dir);
                let mut display = crate::dept_grants::DisplayCreatorAccessCache::load(self).await;
                let mut tasks = Vec::new();
                for row in &rows {
                    let mut value = Self::cron_row_to_json(row);
                    // Admin controls mirror the existing Admin RPC authority;
                    // the dispatch response filter removes other owners' Personal rows.
                    value["can_manage"] = json!(true);
                    value["can_edit"] = json!(true);
                    value["can_resume"] = json!(true);
                    value["can_run"] = json!(true);
                    let legacy = matches!(store.workflow_binding(&row.id).await, Ok(None));
                    let target = crate::cron_scheduler::scoped_cron_target_allowed(&*self.registry.read().await, &row.agent_id);
                    value["can_trial"] = json!(legacy && target && self.cron_mail_trial_available(row, user));
                    value["creator_access_lost"] = json!(display.display_creator_access_lost(
                        row.created_by_user_id.as_deref(), &row.agent_id));
                    let active_snap = queue_summary.per_task.get(&row.id);
                    let latest_run = if active_snap.is_none() {
                        store
                            .list_runs_for_task(&row.id, 1)
                            .await
                            .ok()
                            .and_then(|mut v| v.pop())
                    } else {
                        None
                    };
                    Self::attach_queue_fields(&mut value, active_snap, latest_run.as_ref());
                    tasks.push(value);
                }
                let oldest_iso = queue_summary
                    .oldest_queued_at
                    .and_then(|ts| chrono::DateTime::<Utc>::from_timestamp(ts, 0))
                    .map(|dt| dt.to_rfc3339());
                WsFrame::ok_response(
                    "",
                    json!({
                        "tasks": tasks,
                        "queue_summary": {
                            "max_concurrent": cron_cfg.max_concurrent,
                            "max_concurrent_cron": cron_cfg.max_concurrent,
                            "queued_count": queue_summary.queued_count,
                            "running_count": queue_summary.running_count,
                            "deferred_count": queue_summary.deferred_count,
                            "oldest_queued_at": oldest_iso,
                        }
                    }),
                )
            }
            Err(e) => WsFrame::error_response("", &format!("list cron tasks: {e}")),
        }
    }

    /// WP6 — announce a cron mutation made through the dashboard.
    ///
    /// Deliberately routed through [`crate::dashboard_feedback::emit`] (the
    /// `events.db` path the MCP `tasks_create`-with-`schedule` / `*_cron_task` tools use)
    /// rather than [`Self::broadcast_event`]: one emitter, one whitelist, and
    /// one place to change if the transport ever moves. The acting browser tab
    /// already refetches locally — this is what makes a *second* tab, or the
    /// operator's phone, agree with it. Called only on success paths; a failed
    /// mutation announces nothing, so no client refetches to discover that
    /// nothing changed.
    pub(crate) async fn emit_cron_changed(&self, payload: Value) {
        crate::dashboard_feedback::emit(
            &self.home_dir,
            crate::dashboard_feedback::EV_CRON_CHANGED,
            payload,
        )
        .await;
    }

    pub(crate) async fn handle_cron_add(&self, params: Value) -> WsFrame {
        self.handle_cron_add_with_creator(params, None).await
    }

    // Creator identity is host-supplied, never read from RPC parameters.
    pub(super) async fn handle_cron_add_with_creator(&self, params: Value, creator: Option<&UserContext>) -> WsFrame {
        let name = match params.get("name").and_then(|v| v.as_str()) {
            Some(n) if !n.is_empty() => n.to_string(),
            _ => return WsFrame::error_response("", "Missing 'name' parameter"),
        };
        if let Err(message) = crate::scheduled_webchat::check_name(&name) {
            return WsFrame::error_response("", &message);
        }
        // Accept both `cron` (new) and `schedule` (legacy) from the dashboard.
        let cron_expr = params
            .get("cron")
            .or_else(|| params.get("schedule"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if cron_expr.is_empty() {
            return WsFrame::error_response("", "Missing 'cron' parameter");
        }
        // Validate (accept 5- or 6-field). `normalise_cron` turns 5 fields into 6.
        let normalised = crate::cron_scheduler::normalise_cron(&cron_expr);
        if normalised.parse::<cron::Schedule>().is_err() {
            return WsFrame::error_response("", &format!("Invalid cron expression: {cron_expr}"));
        }
        let agent_id = params
            .get("agent_id")
            .and_then(|v| v.as_str())
            .unwrap_or("default")
            .to_string();
        // `task` is the actual prompt body; `action` is kept as a legacy alias.
        let task_body = params
            .get("task")
            .or_else(|| params.get("prompt"))
            .or_else(|| params.get("action"))
            .and_then(|v| v.as_str())
            .unwrap_or("heartbeat")
            .to_string();

        let store = match self.cron_store().await {
            Ok(s) => s,
            Err(f) => return f,
        };

        // Enforce unique name for friendly dashboard UX.
        match store.get_by_name(&name).await {
            Ok(Some(_)) => {
                return WsFrame::error_response("", &format!("Cron task '{name}' already exists"));
            }
            Ok(None) => {}
            Err(e) => return WsFrame::error_response("", &format!("lookup: {e}")),
        }

        let notify_channel = params
            .get("notify_channel")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from);
        let notify_chat_id = params
            .get("notify_chat_id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from);
        let notify_thread_id = params
            .get("notify_thread_id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from);
        if notify_channel.is_some() != notify_chat_id.is_some() {
            return WsFrame::error_response(
                "",
                "notify_channel and notify_chat_id must be set together",
            );
        }
        // RM-124: a WebChat target only ever comes from the conversation the
        // schedule was created in, never from a form field.
        if let Err(message) = crate::scheduled_webchat::refuse_supplied_target(
            notify_channel.as_deref(), notify_chat_id.as_deref(), None,
        ) {
            return WsFrame::error_response("", message);
        }

        // Optional cron_timezone — validated against the IANA database so
        // typos surface at the dashboard instead of at firing time.
        let cron_timezone = params
            .get("cron_timezone")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        if let Some(ref tz_name) = cron_timezone {
            if duduclaw_core::parse_timezone(tz_name).is_none() {
                return WsFrame::error_response(
                    "",
                    &format!(
                        "Unknown cron_timezone '{tz_name}'. Use an IANA name like 'Asia/Taipei'."
                    ),
                );
            }
        }

        let (cron_timezone, zone_note) = match cron_timezone {
            Some(zone) => (Some(zone), None),
            None => {
                let choice = company_timezone::default_for_new_schedule(
                    &company_timezone::read(&self.home_dir), false, Utc::now(),
                );
                (Some(choice.zone), company_timezone::zone_note_zh(&choice.source))
            }
        };

        // G3 event-trigger fields. `trigger_kind` defaults to "time" (legacy).
        // Unknown kinds are rejected (strict) so a typo surfaces here rather
        // than silently degrading to a schedule-only task.
        let trigger_kind_str = params
            .get("trigger_kind")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("time")
            .to_string();
        let trigger_kind = match crate::condition_eval::TriggerKind::parse_strict(&trigger_kind_str)
        {
            Some(k) => k,
            None => {
                return WsFrame::error_response(
                    "",
                    &format!(
                        "Unknown trigger_kind '{trigger_kind_str}'. Use 'time', 'condition', or 'on_exit'."
                    ),
                );
            }
        };
        let condition_script = params
            .get("condition_script")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(String::from);
        let watch_command = params
            .get("watch_command")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(String::from);
        // A condition/on_exit task without its script/command would fail closed
        // forever — reject at creation time.
        if matches!(trigger_kind, crate::condition_eval::TriggerKind::Condition)
            && condition_script.is_none()
        {
            return WsFrame::error_response(
                "",
                "trigger_kind 'condition' requires a non-empty 'condition_script'",
            );
        }
        if matches!(trigger_kind, crate::condition_eval::TriggerKind::OnExit)
            && watch_command.is_none()
        {
            return WsFrame::error_response(
                "",
                "trigger_kind 'on_exit' requires a non-empty 'watch_command'",
            );
        }

        let mut row = CronTaskRow::new(
            uuid::Uuid::new_v4().to_string(),
            name.clone(),
            agent_id.clone(),
            cron_expr.clone(),
            task_body,
        );
        if let Some(ctx) = creator {
            row.created_by_user_id = Some(ctx.user_id.clone());
            row.on_behalf_of = Some(format!("user:{}", ctx.user_id));
        }
        row.notify_channel = notify_channel;
        row.notify_chat_id = notify_chat_id;
        row.notify_thread_id = notify_thread_id;
        row.cron_timezone = cron_timezone;
        row.trigger_kind = trigger_kind.as_db().to_string();
        row.condition_script = condition_script;
        row.watch_command = watch_command;
        if let Err(e) = store.insert(&row).await {
            return WsFrame::error_response("", &format!("insert: {e}"));
        }
        self.notify_cron_reload().await;
        self.emit_cron_changed(json!({
            "action": "created",
            "id": row.id,
            "name": name,
            "cron": cron_expr,
            "agent_id": agent_id,
        }))
        .await;
        info!(name = %name, cron = %cron_expr, agent_id = %agent_id, "Cron task added");
        WsFrame::ok_response(
            "",
            json!({ "success": true, "task": Self::cron_row_to_json(&row), "zone_note": zone_note }),
        )
    }

    pub(crate) async fn handle_cron_update(&self, params: Value) -> WsFrame {
        let id = match params.get("id").and_then(|v| v.as_str()) {
            Some(s) if !s.is_empty() => s.to_string(),
            _ => return WsFrame::error_response("", "Missing 'id' parameter"),
        };

        let store = match self.cron_store().await {
            Ok(s) => s,
            Err(f) => return f,
        };

        let existing = match store.get(&id).await {
            Ok(Some(row)) => row,
            Ok(None) => return WsFrame::error_response("", &format!("Cron task '{id}' not found")),
            Err(e) => return WsFrame::error_response("", &format!("lookup: {e}")),
        };

        // A rename must respect the name cap; echoing a legacy name unchanged passes.
        if let Some(n) = params.get("name").and_then(|v| v.as_str()) {
            if n != existing.name {
                if let Err(message) = crate::scheduled_webchat::check_name(n) {
                    return WsFrame::error_response("", &message);
                }
            }
        }
        let name = params
            .get("name")
            .and_then(|v| v.as_str())
            .map(String::from)
            .unwrap_or(existing.name);
        let agent_id = params
            .get("agent_id")
            .and_then(|v| v.as_str())
            .map(String::from)
            .unwrap_or(existing.agent_id);
        let cron_expr = params
            .get("cron")
            .or_else(|| params.get("schedule"))
            .and_then(|v| v.as_str())
            .map(String::from)
            .unwrap_or(existing.cron);
        let task_body = params
            .get("task")
            .or_else(|| params.get("prompt"))
            .and_then(|v| v.as_str())
            .map(String::from)
            .unwrap_or(existing.task);
        let enabled = params
            .get("enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(existing.enabled);

        // Validate cron expression before persisting.
        let normalised = crate::cron_scheduler::normalise_cron(&cron_expr);
        if normalised.parse::<cron::Schedule>().is_err() {
            return WsFrame::error_response("", &format!("Invalid cron expression: {cron_expr}"));
        }
        // RM-124: a WebChat target cannot be typed in; echoing the stored one
        // back unchanged (an edit form round-trip) is fine.
        if params.get("notify_channel").is_some() || params.get("notify_chat_id").is_some() {
            let field = |key: &str| params.get(key).and_then(|v| v.as_str()).filter(|s| !s.is_empty());
            if let Err(message) = crate::scheduled_webchat::refuse_supplied_target(
                field("notify_channel"), field("notify_chat_id"),
                Some((existing.notify_channel.as_deref(), existing.notify_chat_id.as_deref())),
            ) {
                return WsFrame::error_response("", message);
            }
        }

        match store
            .update_fields(&id, &name, &agent_id, &cron_expr, &task_body, enabled)
            .await
        {
            Ok(true) => {}
            Ok(false) => {
                return WsFrame::error_response("", &format!("Cron task '{id}' not found"));
            }
            Err(e) => return WsFrame::error_response("", &format!("update: {e}")),
        }

        // Optional: only touch notify_* when any of those keys are present
        // in the payload. Absence means "leave existing values alone".
        let has_notify_update = params.get("notify_channel").is_some()
            || params.get("notify_chat_id").is_some()
            || params.get("notify_thread_id").is_some();
        if has_notify_update {
            let notify_channel = params
                .get("notify_channel")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty());
            let notify_chat_id = params
                .get("notify_chat_id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty());
            let notify_thread_id = params
                .get("notify_thread_id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty());
            if notify_channel.is_some() != notify_chat_id.is_some() {
                return WsFrame::error_response(
                    "",
                    "notify_channel and notify_chat_id must be set together",
                );
            }
            if let Err(e) = store
                .update_notify(&id, notify_channel, notify_chat_id, notify_thread_id)
                .await
            {
                return WsFrame::error_response("", &format!("update_notify: {e}"));
            }
        }

        // Optional cron_timezone update — empty string clears it.
        if params.get("cron_timezone").is_some() {
            let tz_input = params
                .get("cron_timezone")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            let tz_to_store: Option<&str> = if tz_input.is_empty() {
                None
            } else {
                if duduclaw_core::parse_timezone(tz_input).is_none() {
                    return WsFrame::error_response(
                        "",
                        &format!(
                            "Unknown cron_timezone '{tz_input}'. Use an IANA name like 'Asia/Taipei'."
                        ),
                    );
                }
                Some(tz_input)
            };
            if let Err(e) = store.update_cron_timezone(&id, tz_to_store).await {
                return WsFrame::error_response("", &format!("update_cron_timezone: {e}"));
            }
        }

        // G3 event-trigger update — only touch these columns when any of the
        // three keys is present. Absent keys mean "leave existing values". An
        // empty-string script/command clears it.
        let has_trigger_update = params.get("trigger_kind").is_some()
            || params.get("condition_script").is_some()
            || params.get("watch_command").is_some();
        if has_trigger_update {
            let trigger_kind_str = match params.get("trigger_kind") {
                Some(v) => v.as_str().map(str::trim).unwrap_or("").to_string(),
                None => existing.trigger_kind.clone(),
            };
            let trigger_kind = match crate::condition_eval::TriggerKind::parse_strict(
                &trigger_kind_str,
            ) {
                Some(k) => k,
                None => {
                    return WsFrame::error_response(
                        "",
                        &format!(
                            "Unknown trigger_kind '{trigger_kind_str}'. Use 'time', 'condition', or 'on_exit'."
                        ),
                    );
                }
            };
            let condition_script: Option<String> = match params.get("condition_script") {
                Some(v) => v
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from),
                None => existing.condition_script.clone(),
            };
            let watch_command: Option<String> = match params.get("watch_command") {
                Some(v) => v
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from),
                None => existing.watch_command.clone(),
            };
            if matches!(trigger_kind, crate::condition_eval::TriggerKind::Condition)
                && condition_script.is_none()
            {
                return WsFrame::error_response(
                    "",
                    "trigger_kind 'condition' requires a non-empty 'condition_script'",
                );
            }
            if matches!(trigger_kind, crate::condition_eval::TriggerKind::OnExit)
                && watch_command.is_none()
            {
                return WsFrame::error_response(
                    "",
                    "trigger_kind 'on_exit' requires a non-empty 'watch_command'",
                );
            }
            if let Err(e) = store
                .update_trigger(
                    &id,
                    trigger_kind.as_db(),
                    condition_script.as_deref(),
                    watch_command.as_deref(),
                )
                .await
            {
                return WsFrame::error_response("", &format!("update_trigger: {e}"));
            }
        }

        self.notify_cron_reload().await;
        self.emit_cron_changed(json!({ "action": "updated", "id": id }))
            .await;
        info!(id = %id, "Cron task updated");
        WsFrame::ok_response("", json!({ "success": true, "id": id }))
    }

    pub(crate) async fn handle_cron_set_enabled(&self, params: Value, enabled: bool) -> WsFrame {
        let store = match self.cron_store().await {
            Ok(s) => s,
            Err(f) => return f,
        };

        // Accept either `id` (preferred) or `name` (legacy).
        let result = if let Some(id) = params.get("id").and_then(|v| v.as_str()) {
            store.set_enabled(id, enabled).await
        } else if let Some(name) = params.get("name").and_then(|v| v.as_str()) {
            store.set_enabled_by_name(name, enabled).await
        } else {
            return WsFrame::error_response("", "Missing 'id' or 'name' parameter");
        };

        match result {
            Ok(true) => {
                self.notify_cron_reload().await;
                self.emit_cron_changed(json!({
                    "action": "toggled",
                    "id": params.get("id").and_then(|v| v.as_str()),
                    "name": params.get("name").and_then(|v| v.as_str()),
                    "enabled": enabled,
                }))
                .await;
                info!(enabled, "Cron task enable state changed");
                WsFrame::ok_response("", json!({ "success": true, "enabled": enabled }))
            }
            // `Ok(false)` = no row matched. Nothing changed, so nothing is
            // announced — same fail-quiet rule as the MCP side.
            Ok(false) => WsFrame::error_response("", "Cron task not found"),
            Err(e) => WsFrame::error_response("", &format!("set_enabled: {e}")),
        }
    }

    pub(crate) async fn handle_cron_remove(&self, params: Value) -> WsFrame {
        let store = match self.cron_store().await {
            Ok(s) => s,
            Err(f) => return f,
        };

        // The gateway deletes a removed job's origin proof record with it.
        let result = if let Some(id) = params.get("id").and_then(|v| v.as_str()) {
            crate::recipient_guard::origin::delete_cron_task(&self.home_dir, &store, id).await
        } else if let Some(name) = params.get("name").and_then(|v| v.as_str()) {
            let proofs: Vec<String> = match store.list_all().await {
                Ok(rows) => rows.into_iter().filter(|row| row.name == name)
                    .filter_map(|row| row.notify_origin_proof).collect(),
                Err(e) => return WsFrame::error_response("", &format!("delete: {e}")),
            };
            let deleted = store.delete_by_name(name).await;
            if matches!(deleted, Ok(true)) {
                crate::recipient_guard::origin::forget_async(&self.home_dir, proofs).await;
            }
            deleted
        } else {
            return WsFrame::error_response("", "Missing 'id' or 'name' parameter");
        };

        match result {
            Ok(true) => {
                self.notify_cron_reload().await;
                self.emit_cron_changed(json!({
                    "action": "removed",
                    "id": params.get("id").and_then(|v| v.as_str()),
                    "name": params.get("name").and_then(|v| v.as_str()),
                }))
                .await;
                info!("Cron task removed");
                WsFrame::ok_response("", json!({ "success": true }))
            }
            Ok(false) => WsFrame::error_response("", "Cron task not found"),
            Err(e) => WsFrame::error_response("", &format!("delete: {e}")),
        }
    }

    /// Trigger a single immediate ("test") execution of a cron task. Routes
    /// through the live [`CronScheduler::run_now`] so the run takes the exact
    /// same path as a scheduled fire (trigger gate + execute + run history).
    /// Returns immediately; the outcome lands in the task's run history, which
    /// the dashboard picks up on its next `cron.list` refresh.
    pub(crate) async fn handle_cron_run_now(&self, params: Value) -> WsFrame {
        self.handle_cron_run_now_as(params, None).await
    }

    pub(crate) async fn handle_cron_run_now_as(&self, params: Value, actor: Option<&UserContext>) -> WsFrame {
        if params.get("trial").is_some_and(|v| v != &Value::Bool(false)) {
            return WsFrame::error_response("", "Mail trial requires a scoped dashboard user");
        }
        let id = match params.get("id").and_then(|v| v.as_str()) {
            Some(s) if !s.is_empty() => s.to_string(),
            _ => return WsFrame::error_response("", "Missing 'id' parameter"),
        };
        let scheduler = match self.cron_scheduler.read().await.as_ref() {
            Some(s) => s.clone(),
            None => {
                return WsFrame::error_response(
                    "",
                    "Cron scheduler not initialized yet — retry in a moment",
                );
            }
        };
        // Reusing this id reconnects to the same typed workflow run; it never
        // consumes or substitutes the next scheduled occurrence.
        let (display_name, typed) = match scheduler.run_now_metadata(&id).await {
            Ok(metadata) => metadata,
            Err(error) => return WsFrame::error_response("", &error),
        };
        // E-H4: a workflow routine requires the caller's request id, so a
        // retry of the same click reconnects to the same run.
        let routed = match scheduler.requires_routed_request(&id).await {
            Ok(routed) => routed,
            Err(error) => return WsFrame::error_response("", &error),
        };
        if routed && actor.is_none() {
            return WsFrame::error_response("", "routed Cron requires an authenticated dashboard user");
        }
        let request_id = match params.get("request_id").and_then(Value::as_str) {
            Some(r) if !r.is_empty() => r.to_owned(),
            _ if typed => {
                return WsFrame::error_response(
                    "",
                    crate::cron_scheduler::WORKFLOW_MANUAL_REQUEST_ID_REQUIRED,
                );
            }
            _ if routed => return WsFrame::error_response("", "routed Cron requires a stable request_id"),
            _ => uuid::Uuid::new_v4().to_string(),
        };
        let result = match actor.filter(|_| routed) {
            Some(actor) => scheduler.run_now_as(&id, &request_id, actor).await,
            None => scheduler.run_now_with_request_id(&id, &request_id).await,
        };
        match result {
            Ok(result) => {
                let run_id = typed.then_some(result);
                // The run's actual state (a reconnect may find it finished).
                let run_status = match &run_id {
                    Some(run_id) => match self.workflow_store().await {
                        Ok(store) => store
                            .get_run(run_id)
                            .await
                            .ok()
                            .flatten()
                            .map(|run| json!(run.status)),
                        Err(_) => None,
                    },
                    None => None,
                };
                let name = display_name;
                // The run itself is async; what changed synchronously is the
                // task's run history, which `cron.list` carries — so a refetch
                // is exactly the right reaction here too.
                self.emit_cron_changed(json!({ "action": "ran", "id": id, "name": name }))
                    .await;
                info!(id = %id, name = %name, "Cron task manual run-now triggered");
                WsFrame::ok_response(
                    "",
                    json!({ "success": true, "id": id, "name": name, "run_id": run_id, "run_status": run_status, "request_id": request_id })
                )
            }
            Err(e) => WsFrame::error_response("", &format!("run cron task: {e}")),
        }
    }

    /// Return the built-in "office scheduling" templates so the dashboard can
    /// prefill the routine create dialog. Pure constants — no store access.
    pub(crate) async fn handle_cron_templates(&self) -> WsFrame {
        WsFrame::ok_response(
            "",
            json!({ "templates": crate::cron_templates::templates_json() }),
        )
    }

    /// Admin-only aggregate status of the persistent cron execution queue and
    /// live concurrency/interactive settings.
    pub(super) async fn handle_cron_queue_status(&self) -> WsFrame {
        let store = match self.cron_store().await {
            Ok(s) => s,
            Err(f) => return f,
        };
        let now_unix = Utc::now().timestamp();
        let summary = match store.active_queue_summary(now_unix).await {
            Ok(summary) => summary,
            Err(err) => return WsFrame::error_response("", &format!("cron queue status: {err}")),
        };
        let cfg = crate::cron_config::CronConfig::from_home(&self.home_dir);
        let gate = crate::interactive_activity::gate_for_home(&self.home_dir);
        let oldest_iso = summary
            .oldest_queued_at
            .and_then(|ts| chrono::DateTime::<Utc>::from_timestamp(ts, 0))
            .map(|dt| dt.to_rfc3339());
        WsFrame::ok_response(
            "",
            json!({
                "max_concurrent": cfg.max_concurrent,
                "max_concurrent_cron": cfg.max_concurrent,
                "max_queue_wait_secs": cfg.max_queue_wait_secs,
                "max_queue_depth": cfg.max_queue_depth,
                "max_defer_secs": cfg.max_defer_secs,
                "interactive_priority": cfg.interactive_priority,
                "interactive_cron_concurrency": cfg.interactive_cron_concurrency,
                "interactive_cooldown_secs": cfg.interactive_cooldown_secs,
                "interactive_active_turns": gate.active_turns(),
                "interactive_busy": gate.is_busy(cfg.interactive_cooldown_secs),
                "queued_count": summary.queued_count,
                "running_count": summary.running_count,
                "deferred_count": summary.deferred_count,
                "oldest_queued_at": oldest_iso,
            }),
        )
    }

    /// Admin-only cancellation of a single pending `queued` run by `run_id`.
    /// Never cancels `running` or terminal rows.
    pub(super) async fn handle_cron_cancel_queued(&self, params: Value) -> WsFrame {
        let run_id = params
            .get("run_id")
            .or_else(|| params.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if run_id.is_empty() {
            return WsFrame::error_response("", "Missing 'run_id' parameter");
        }
        let store = match self.cron_store().await {
            Ok(s) => s,
            Err(f) => return f,
        };
        let now_unix = Utc::now().timestamp();
        match store
            .cancel_queued_run(run_id, now_unix, Some("cancelled_by_admin"))
            .await
        {
            Ok(cancelled) => {
                if cancelled {
                    self.emit_cron_changed(json!({
                        "action": "cancelled_queued",
                        "run_id": run_id,
                    }))
                    .await;
                }
                WsFrame::ok_response(
                    "",
                    json!({
                        "success": cancelled,
                        "cancelled": cancelled,
                        "run_id": run_id,
                    }),
                )
            }
            Err(err) => WsFrame::error_response("", &format!("cancel queued run: {err}")),
        }
    }
}

#[cfg(test)]
mod delivery_fields_tests {
    use super::*;
    #[test]
    fn dashboard_keeps_execution_status_and_adds_delivery_status() {
        let mut row = CronTaskRow::new("id".into(), "Daily".into(), "sales".into(), "0 9 * * *".into(), "report".into());
        row.last_status = Some("success".into());
        row.last_delivery_status = Some("delivery_failed".into());
        row.last_delivery_reason = Some("notification_delivery_failed".into());
        let value = MethodHandler::cron_row_to_json(&row);
        assert_eq!(value["last_status"], "success");
        assert_eq!(value["last_delivery_status"], "delivery_failed");
        assert_eq!(value["last_delivery_reason"], "notification_delivery_failed");
    }
}

#[cfg(test)]
mod company_timezone_tests {
    use super::*;

    fn payload(frame: WsFrame) -> Value {
        match frame {
            WsFrame::Response { ok: true, payload: Some(value), .. } => value,
            other => panic!("expected success: {other:?}"),
        }
    }

    #[tokio::test]
    async fn company_zone_change_does_not_move_rows_created_earlier() {
        use chrono::TimeZone;
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("config.toml");
        std::fs::write(&config, "[general]\ncompany_timezone = 'Asia/Taipei'\n").unwrap();
        let handler = MethodHandler::new(home.path().to_path_buf()).await;
        let store = Arc::new(CronStore::open(home.path()).unwrap());
        handler.set_cron_store(store.clone()).await;
        let first = payload(handler.handle_cron_add(json!({
            "name": "First", "agent_id": "worker", "cron": "0 9 * * *", "task": "report",
        })).await);
        assert_eq!(first["task"]["cron_timezone"], "Asia/Taipei");
        assert!(first["zone_note"].is_null());
        let id = first["task"]["id"].as_str().unwrap();
        let now = Utc.with_ymd_and_hms(2026, 11, 27, 0, 0, 0).unwrap();
        let expected = Some(Utc.with_ymd_and_hms(2026, 11, 27, 1, 0, 0).unwrap());
        assert_eq!(crate::cron_scheduler::next_run(&store.get(id).await.unwrap().unwrap(), now), expected);
        std::fs::write(&config, "[general]\ncompany_timezone = 'Asia/Tokyo'\n").unwrap();
        payload(handler.handle_cron_update(json!({"id": id, "task": "updated report"})).await);
        let stored = store.get(id).await.unwrap().unwrap();
        assert_eq!(stored.cron_timezone.as_deref(), Some("Asia/Taipei"));
        assert_eq!(crate::cron_scheduler::next_run(&stored, now), expected);
        let second = payload(handler.handle_cron_add(json!({
            "name": "Second", "agent_id": "worker", "cron": "0 9 * * *", "task": "report",
        })).await);
        assert_eq!(second["task"]["cron_timezone"], "Asia/Tokyo");
    }

    #[tokio::test]
    async fn admin_default_with_dst_company_zone_keeps_zone() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("config.toml"), "[general]\ncompany_timezone = 'America/New_York'\n").unwrap();
        let handler = MethodHandler::new(home.path().to_path_buf()).await;
        handler.set_cron_store(Arc::new(CronStore::open(home.path()).unwrap())).await;
        let created = payload(handler.handle_cron_add(json!({
            "name": "Morning", "agent_id": "worker", "cron": "0 9 * * *", "task": "report",
        })).await);
        assert_eq!(created["task"]["cron_timezone"], "America/New_York");
        assert!(created["zone_note"].is_null());
    }
}

#[cfg(test)]
mod queue_rpc_tests {
    use super::*;
    use crate::cron_store::{
        EnqueueOutcome, EnqueueRequest, QueueRunStatus, QueueRunSubstatus, QueueSettlement,
    };

    fn ok_payload(frame: WsFrame) -> Value {
        match frame {
            WsFrame::Response { ok: true, payload: Some(value), .. } => value,
            other => panic!("expected ok response, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn cron_list_queue_status_cancel_queued_and_non_admin_boundary() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join("config.toml"),
            "[cron]\nmax_concurrent = 6\nmax_queue_wait_secs = 900\nmax_defer_secs = 120\n",
        )
        .unwrap();
        let handler = MethodHandler::new(home.path().to_path_buf()).await;
        let store = Arc::new(CronStore::open(home.path()).unwrap());
        handler.set_cron_store(store.clone()).await;

        let t_queued = CronTaskRow::new("t-q".into(), "Queued Job".into(), "worker".into(), "0 8 * * *".into(), "work".into());
        let t_uncertain = CronTaskRow::new("t-u".into(), "Uncertain Job".into(), "worker".into(), "0 9 * * *".into(), "work".into());
        store.insert(&t_queued).await.unwrap();
        store.insert(&t_uncertain).await.unwrap();

        let q_row = match store
            .enqueue_run(EnqueueRequest::scheduled("t-q", 1_750_000_000, None, None), 1_750_000_010, 900, 200)
            .await
            .unwrap()
        {
            EnqueueOutcome::Enqueued(r) => r,
            other => panic!("{other:?}"),
        };
        store.mark_first_deferred_once(1_750_000_020).await.unwrap();

        let u_row = match store
            .enqueue_run(EnqueueRequest::scheduled("t-u", 1_750_000_000, None, None), 1_750_000_005, 900, 200)
            .await
            .unwrap()
        {
            EnqueueOutcome::Enqueued(r) => r,
            other => panic!("{other:?}"),
        };
        store.claim_next_run("boot-1", 1_750_000_015, None).await.unwrap();
        store
            .complete_run(&QueueSettlement::Finished {
                run_id: u_row.id.clone(),
                status: QueueRunStatus::Completed,
                substatus: Some(QueueRunSubstatus::DeliveryUncertain),
                finished_at: 1_750_000_030,
                error: Some(crate::cron_store::DELIVERY_UNCERTAIN_ON_RESTART.into()),
            })
            .await
            .unwrap();

        let admin = UserContext::admin_fallback();
        let non_admin = UserContext {
            user_id: "emp-1".into(),
            email: "emp@example.invalid".into(),
            role: UserRole::Employee,
            agent_access: std::collections::HashMap::from([(
                "worker".into(),
                AccessLevel::Operator,
            )]),
            ..UserContext::admin_fallback()
        };

        // Non-Admin must be refused for cron.queue_status and cron.cancel_queued.
        for method in ["cron.queue_status", "cron.cancel_queued"] {
            let resp = handler
                .handle_scoped_cron(method, json!({ "run_id": q_row.id }), &non_admin)
                .await;
            assert!(
                matches!(resp, WsFrame::Response { ok: false, .. }),
                "non-admin must be denied {method}: {resp:?}"
            );
        }

        // Admin cron.queue_status exposes configured limits and live queue counts.
        let status = ok_payload(
            handler
                .handle_scoped_cron("cron.queue_status", json!({}), &admin)
                .await,
        );
        assert_eq!(status["max_concurrent"], 6);
        assert_eq!(status["max_concurrent_cron"], 6);
        assert_eq!(status["queued_count"], 1);
        assert_eq!(status["running_count"], 0);
        assert_eq!(status["deferred_count"], 1);

        // Admin cron.list exposes queue fields + queue_summary.
        let list = ok_payload(
            handler
                .handle_scoped_cron("cron.list", json!({}), &admin)
                .await,
        );
        assert_eq!(list["queue_summary"]["max_concurrent_cron"], 6);
        assert_eq!(list["queue_summary"]["queued_count"], 1);
        let tasks = list["tasks"].as_array().unwrap();
        let listed_q = tasks.iter().find(|t| t["id"] == "t-q").unwrap();
        assert_eq!(listed_q["queue_state"], "queued");
        assert_eq!(listed_q["queue_run_id"], q_row.id);
        assert_eq!(listed_q["queue_position"], 1);
        assert!(listed_q["enqueued_at"].is_string());
        assert!(listed_q["started_at"].is_null());

        let listed_u = tasks.iter().find(|t| t["id"] == "t-u").unwrap();
        assert_eq!(listed_u["queue_state"], "completed");
        assert_eq!(listed_u["queue_substatus"], "delivery_uncertain");
        assert!(listed_u["enqueued_at"].is_string());
        assert!(listed_u["started_at"].is_string());
        assert!(listed_u["finished_at"].is_string());

        // Admin cron.cancel_queued cancels the pending queued run.
        let cancelled = ok_payload(
            handler
                .handle_scoped_cron("cron.cancel_queued", json!({ "run_id": q_row.id }), &admin)
                .await,
        );
        assert_eq!(cancelled["cancelled"], true);
        assert_eq!(
            store.get_queued_run(&q_row.id).await.unwrap().unwrap().status,
            QueueRunStatus::Cancelled
        );
    }
}
