use super::*;

/// Returned with a goal created while autonomous execution is paused: the
/// goal exists, but the goal loop will not pick it up until it is resumed.
pub(crate) const GOAL_PAUSED_NOTE: &str = "The goal was created, but autonomous execution is paused, so it will not start until autonomous execution is resumed. 目標已建立，但自主執行目前已暫停，恢復自主執行後才會開始。";

/// Whether autonomous execution is paused for `agent`'s goal loop
/// (installation-wide or for that employee). An unreadable pause state
/// counts as paused, as the gate itself treats it. Other refusals (a
/// missing or non-operational employee) are not a pause and get no note.
pub(crate) fn goal_start_paused(home: &std::path::Path, agent: &str) -> bool {
    match duduclaw_core::autonomy_gate::check(home, agent, duduclaw_core::autonomy_gate::AutonomyPath::GoalLoop) {
        Ok(()) => false,
        Err(info) => matches!(info.reason.as_str(), "global_pause" | "agent_pause" | "state_unreadable"),
    }
}

pub(crate) fn task_row_to_json(row: &duduclaw_gateway::task_store::TaskRow) -> Value {
    let tags: Vec<&str> = row
        .tags
        .split(',')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    serde_json::json!({
        "id": row.id,
        "kind": row.kind,
        "discovery_run_id": row.discovery_run_id,
        "title": row.title,
        "description": row.description,
        "status": row.status,
        "priority": row.priority,
        "assigned_to": row.assigned_to,
        "created_by": row.created_by,
        "created_at": row.created_at,
        "updated_at": row.updated_at,
        "completed_at": row.completed_at,
        "blocked_reason": row.blocked_reason,
        "parent_task_id": row.parent_task_id,
        "tags": tags,
        "message_id": row.message_id,
        "claimed_by": row.claimed_by,
        "lease_expires_at": row.lease_expires_at,
        "lease_renewed_at": row.lease_renewed_at,
        "goal_id": row.goal_id,
        "depends_on": duduclaw_gateway::task_store::parse_depends_on(&row.depends_on),
        "retry_count": row.retry_count,
        "max_retries": row.max_retries,
        "goal_mode": row.goal_mode,
        "cost_cap_cents": row.cost_cap_cents,
        "timeout_secs": row.timeout_secs,
        "acceptance_criteria": row.acceptance_criteria,
        // H9-G goal contract freeze: the immutable snapshot taken at goal
        // creation, when one exists (see `TaskRow::acceptance_criteria_baseline`).
        "acceptance_criteria_baseline": row.acceptance_criteria_baseline,
        // WP-G2: the raw `<criteria_status>` tag never reaches a display copy.
        "result_summary": duduclaw_gateway::goal_loop::criteria_ledger::display_result_summary(
            row.criteria_ledger.as_deref(),
            row.result_summary.as_deref(),
        ),
        "judge_feedback": row.judge_feedback,
        // Iterative Kanban (v1.45): revision-round cache + agent clock.
        "revision_round": row.revision_round,
        "diminishing": row.diminishing,
        "agent_seconds": row.agent_seconds,
    })
}

pub(crate) fn activity_row_to_json(row: &duduclaw_gateway::task_store::ActivityRow) -> Value {
    serde_json::json!({
        "id": row.id,
        "type": row.event_type,
        "agent_id": row.agent_id,
        "task_id": row.task_id,
        "summary": row.summary,
        "timestamp": row.timestamp,
        "metadata": row.metadata,
    })
}

pub(crate) async fn append_activity(
    store: &duduclaw_gateway::task_store::TaskStore,
    event_type: &str,
    agent_id: &str,
    task_id: Option<&str>,
    summary: &str,
    metadata: Option<String>,
) {
    let row = duduclaw_gateway::task_store::ActivityRow {
        id: uuid::Uuid::new_v4().to_string(),
        event_type: event_type.to_string(),
        agent_id: agent_id.to_string(),
        task_id: task_id.map(|s| s.to_string()),
        summary: summary.to_string(),
        timestamp: chrono::Utc::now().to_rfc3339(),
        metadata,
    };
    let _ = store.append_activity(&row).await;
}

pub(crate) fn clamp_limit(args: &Value, default: i64, max: i64) -> i64 {
    let n = args
        .get("limit")
        .and_then(|v| v.as_i64())
        .unwrap_or(default);
    n.max(1).min(max)
}

/// List tasks. `default_agent` is the default `assigned_to` filter; an AI
/// employee caller (`actor` = `Agent`) only sees tasks the task audience lets
/// it read (`agent_may_read_task_row`: open tasks, its own, or a list naming
/// it); operators are unrestricted.
#[cfg_attr(not(test), allow(dead_code))] // dispatch calls `personal_wildcard::tasks_list`
pub(crate) async fn handle_tasks_list(
    args: &Value,
    home_dir: &Path,
    default_agent: &str,
    actor: RecordActor<'_>,
) -> Value {
    handle_tasks_list_hiding(args, home_dir, default_agent, actor, &Default::default()).await
}

/// [`handle_tasks_list`] without the rows of `hidden` employees (v1.81 P1d,
/// `personal_wildcard.rs`); `total` counts only what is returned.
pub(crate) async fn handle_tasks_list_hiding(
    args: &Value,
    home_dir: &Path,
    default_agent: &str,
    actor: RecordActor<'_>,
    hidden: &std::collections::BTreeSet<String>,
) -> Value {
    let store = match duduclaw_gateway::task_store::TaskStore::open(home_dir) {
        Ok(s) => s,
        Err(e) => return tool_error(&format!("open task store: {e}")),
    };
    let status = args.get("status").and_then(|v| v.as_str());
    let priority = args.get("priority").and_then(|v| v.as_str());
    let assigned_to_raw = args.get("assigned_to").and_then(|v| v.as_str());
    // Default to caller; "*" means all agents
    let assigned_to: Option<&str> = match assigned_to_raw {
        Some("*") => None,
        Some(s) if !s.is_empty() => Some(s),
        _ => Some(default_agent),
    };

    let query = store.list_tasks(status, assigned_to, priority).await;
    let mut rows = match query {
        Ok(r) => r,
        Err(e) => return tool_error(&format!("list tasks: {e}")),
    };
    rows.retain(|row| !hidden.contains(&row.assigned_to));
    rows.retain(|row| a2a_task_access_allowed(home_dir, actor, &row.id, Some(row)));
    if let Some(viewer) = actor.agent() {
        rows.retain(|row| {
            duduclaw_gateway::review_evidence::audience::agent_may_read_task_row(
                home_dir, viewer, row,
            )
        });
    }
    let limit = clamp_limit(args, 20, 100) as usize;
    let tasks: Vec<Value> = rows.iter().take(limit).map(task_row_to_json).collect();
    tool_text(
        &serde_json::json!({
            "tasks": tasks,
            "total": rows.len(),
            "filtered_by_agent": assigned_to,
        })
        .to_string(),
    )
}

/// A plain task may retain an implicit human owner, but any employee
/// assignment (including a damaged profile) must pass the live gate.
fn validate_created_task_assignee(
    home: &Path,
    assignee: &str,
    implicit_operator_task: bool,
) -> std::result::Result<(), &'static str> {
    if implicit_operator_assignee(home, assignee, implicit_operator_task) {
        return Ok(());
    }
    duduclaw_core::agent_seats::validate_task_assignee(home, Some(assignee))
}

fn implicit_operator_assignee(home: &Path, assignee: &str, implicit_operator_task: bool) -> bool {
    implicit_operator_task
        && matches!(duduclaw_core::agent_seats::resolve_agent_seat(home, assignee), Ok(None))
        && matches!(std::fs::symlink_metadata(home.join("agents").join(assignee)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound)
}

/// T5/O4 — the one agent-facing entry point for "create work".
///
/// `kind` chooses the object (`task` = Kanban board row, the default and
/// byte-identical to every pre-merge call; `goal` = an autonomous goal on the
/// shared `goal_create_core` path, contract freeze and `plan_first` included)
/// and `schedule` chooses the rail (a cron expression registers a recurring
/// job on the cron rail; an RFC3339 instant registers a
/// one-shot reminder in `agent_callback` mode).
///
/// **The WP21 C3 delegation gate is enforced once, here**, before any branch
/// runs — that is the point of merging the entry points: a caller can no
/// longer launder a cross-department assignment through whichever of the four
/// old tools happened to check least.
pub(crate) async fn handle_tasks_create(
    args: &Value,
    home_dir: &Path,
    actor: RecordActor<'_>,
) -> Value {
    // The one identity this call acts as: checked by every gate and stamped
    // as `created_by` / activity author.
    if let Err(reason) = check_background_caller(home_dir, actor, "tasks_create") {
        return tool_error(&reason);
    }
    let default_agent = actor.id();
    if let Err(reason) = check_actor_identity(home_dir, actor, "", "tasks_create") {
        return tool_error(&reason);
    }
    let kind = match crate::mcp_alias::resolve_task_kind(args) {
        Ok(k) => k,
        Err(e) => return tool_error(&e),
    };
    let cost_cap_cents = match duduclaw_gateway::goal_create_core::parse_cost_cap_cents(args) {
        Ok(cap) => cap,
        Err(e) => return tool_error(&e),
    };
    if cost_cap_cents.is_some()
        && (kind != crate::mcp_alias::TaskKind::Goal
            || args.get("schedule").is_some_and(|v| !v.is_null()))
    {
        return tool_error("cost_cap_cents is only supported for unscheduled goals");
    }
    let timeout_secs = match duduclaw_gateway::goal_create_core::parse_timeout_secs(args) {
        Ok(secs) => secs,
        Err(e) => return tool_error(&e),
    };
    if timeout_secs.is_some()
        && (kind != crate::mcp_alias::TaskKind::Goal
            || args.get("schedule").is_some_and(|v| !v.is_null()))
    {
        return tool_error("timeout_secs is only supported for unscheduled goals");
    }
    if let Some(cap) = cost_cap_cents {
        let default_cap = match duduclaw_gateway::goal_loop::GoalLoopConfig::cost_cap_default_from_home(home_dir) {
            Ok(cap) => cap,
            Err(e) => return tool_error(&e),
        };
        if actor.agent().is_some() && default_cap > 0 && cap > default_cap {
            return tool_error("only an operator can raise the deployment goal cost ceiling");
        }
    }
    if kind == crate::mcp_alias::TaskKind::Discovery {
        if let Err(message) = duduclaw_core::agent_seats::validate_task_assignee(
            home_dir, args.get("assigned_to").and_then(Value::as_str),
        ) {
            return tool_error(message);
        }
        if args.get("schedule").is_some_and(|value| !value.is_null()) {
            return tool_error("discovery cannot be scheduled through ordinary task workers");
        }
        return Box::pin(handle_discovery_create(args, home_dir, default_agent)).await;
    }
    let schedule = match args.get("schedule") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(raw)) => match crate::mcp_alias::classify_schedule(raw) {
            Ok(spec) => Some(spec),
            Err(e) => return tool_error(&e),
        },
        Some(_) => {
            return tool_error("schedule must be a string (cron expression or RFC3339 instant)");
        }
    };
    let title = args
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if title.is_empty() {
        return tool_error("title is required");
    }
    if title.len() > 200 {
        return tool_error("title must be <= 200 chars");
    }
    // A goal is driven to completion by the goal loop; a schedule registers a
    // recurring/deferred wake-up. Combining them would silently create N
    // independent goals, so it is refused rather than guessed at.
    if kind == crate::mcp_alias::TaskKind::Goal && schedule.is_some() {
        return tool_error(
            "kind=\"goal\" cannot be combined with schedule — a goal runs to completion once; \
             schedule a plain task (kind=\"task\") that creates goals instead",
        );
    }
    let description = args
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let priority = args
        .get("priority")
        .and_then(|v| v.as_str())
        .filter(|p| matches!(*p, "low" | "medium" | "high" | "urgent"))
        .unwrap_or("medium")
        .to_string();
    let explicit_assignee = args.get("assigned_to").and_then(Value::as_str).filter(|s| !s.is_empty());
    let assigned_to = explicit_assignee.unwrap_or(default_agent).to_string();
    let implicit_operator_task = actor.agent().is_none()
        && explicit_assignee.is_none()
        && kind == crate::mcp_alias::TaskKind::Task
        && schedule.is_none();
    // Reject malformed / wildcard agent ids — `assigned_to` is stored verbatim
    // and later used as an equality filter, so an invalid value produces
    // tasks nobody can query.
    if !is_valid_agent_id(&assigned_to) {
        return tool_error(&format!(
            "assigned_to must be a valid agent id (lowercase alphanumeric + hyphens), got: {assigned_to}"
        ));
    }
    if !is_valid_agent_id(default_agent) {
        return tool_error("invalid caller agent id");
    }
    // Report unavailable assignees before any main-target or delegation advice.
    if let Err(message) = validate_created_task_assignee(home_dir, &assigned_to, implicit_operator_task) {
        if let Some(refusal) = duduclaw_gateway::entry_gate::malformed_assignee_refusal(home_dir, &assigned_to) {
            return tool_error(&format!(
                "Task creation refused: the target employee's settings are broken or unavailable. An administrator must fix them before this employee can accept work.\n{}",
                refusal.user_text("mcp:tasks_create", Some("en"), "tasks-create"),
            ));
        }
        return tool_error(message);
    }
    // Scheduling keeps its Admin-only boundary, including the self-target path.
    let principal = host_on_behalf_of(home_dir, default_agent);
    let main_gate = if schedule.is_some() {
        duduclaw_gateway::on_behalf_of::access::check_main_target(home_dir, principal.as_deref(), &assigned_to).await
    } else {
        Box::pin(duduclaw_gateway::on_behalf_of::access::check_main_target_for(
            home_dir, principal.as_deref(), &assigned_to, duduclaw_gateway::on_behalf_of::access::MainUse::Assign,
        )).await
    };
    if let Err(reason) = main_gate { return tool_error(&reason); }
    // ── WP21 C3: department × hierarchy delegation gate ────────
    // Assigning to yourself never invokes the predicate (self-delegation is a
    // hard DENY under every policy in core) — this mirrors tasks_claim, which
    // is unconditionally allowed. System senders (dashboard/heartbeat/...) pass
    // through `check_delegation_allowed` unaffected: the core predicate ALLOWs
    // them before it ever consults the org tree.
    if assigned_to != default_agent {
        let delegated = if schedule.is_some() {
            check_delegation_allowed(home_dir, default_agent, &assigned_to, "tasks_create_schedule").await
        } else {
            super::delegation::check_assignment_delegation_allowed(home_dir, default_agent, &assigned_to, "tasks_create").await
        };
        if let Err(reason) = delegated {
            return tool_error(&reason);
        }
    } else if let Err(reason) = check_human_principal(
        home_dir,
        default_agent,
        &assigned_to,
        if schedule.is_some() { "tasks_create_schedule" } else { "tasks_assign_admitted" },
        duduclaw_core::delegation_policy_from_home(home_dir),
    ).await {
        // A task for yourself needs no employee-tree check, but in enforce
        // mode the person it is for must still be allowed to hand this
        // employee work (no laundering a hand-over through self-assignment).
        return tool_error(&reason);
    }
    // Giving a goal more time than its employee's own `[runtime]
    // timeout_secs` is an Admin decision made on the dashboard; no MCP
    // caller (employee or external key) may widen it, only narrow.
    if let Err(e) = duduclaw_gateway::goal_create_core::check_timeout_widening(
        home_dir,
        &assigned_to,
        timeout_secs,
        false,
    ) {
        return tool_error(&e);
    }
    // Reserved control tags (`outcome:` / `grant:` / `auto-research`) are
    // only ever written by the server itself — `goal_create_core` builds the
    // `outcome:` tag from the `outcome` argument — never taken from a caller.
    if let Some(tags) = args.get("tags").and_then(|v| v.as_str()) {
        if let Err(refusal) =
            check_no_reserved_tags(home_dir, actor, "tasks_create", &assigned_to, tags)
        {
            return refusal;
        }
    }
    // All creation rails (goal, board task, cron and one-shot reminder) share
    // the gateway's effective-artifact gate before writing any record.
    if !implicit_operator_assignee(home_dir, &assigned_to, implicit_operator_task)
        && let Err(refusal) = duduclaw_gateway::entry_gate::check_task_assignee(home_dir, &assigned_to) {
        return tool_error(&format!(
            "Task creation refused: the target employee's settings are broken or unavailable. An administrator must fix them before this employee can accept work.\n{}",
            refusal.user_text("mcp:tasks_create", Some("en"), "tasks-create"),
        ));
    }
    // The person the new task is for: the host env only, never an argument.
    let on_behalf_of = host_on_behalf_of(home_dir, default_agent);

    // ── P2-A H-2 / S-M2: where the new task hangs ────────────────────────
    // A schedule (cron routine or reminder) is not a sub-task: it takes no
    // parent and is not held to the sub-task cap (M3-4).
    let parent_task_id = if schedule.is_some() {
        None
    } else {
        match resolve_parent(home_dir, actor, args, round_env_from_process().as_deref()).await {
            Ok(p) => p,
            Err(refusal) => return refusal,
        }
    };

    // ── O4 branch 1: kind="goal" ─────────────────────────────────────────
    // The SAME function the dashboard `tasks.goal_create` RPC calls — the
    // H9-G acceptance-contract freeze, the structured-outcome parse, the
    // per-goal wall clock / risk boundary and the I-1c plan-first parking all
    // come from there, never from a second copy that could drift.
    if kind == crate::mcp_alias::TaskKind::Goal {
        let store = match duduclaw_gateway::task_store::TaskStore::open(home_dir) {
            Ok(s) => s,
            Err(e) => return tool_error(&format!("open task store: {e}")),
        };
        let description = args
            .get("description")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .filter(|s| !s.trim().is_empty())
            // A goal's description IS the contract; when the caller gave only
            // a title, that title is the goal text (same rule as `/goal`).
            .unwrap_or_else(|| title.to_string());
        let req = duduclaw_gateway::goal_create_core::GoalCreateRequest {
            agent_id: assigned_to.clone(),
            created_by: default_agent.to_string(),
            description,
            acceptance_criteria: args
                .get("acceptance_criteria")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            priority: args
                .get("priority")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            outcome: args
                .get("outcome")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            duration_hours: args.get("duration_hours").and_then(|v| v.as_f64()),
            cost_cap_cents,
            timeout_secs,
            risk_boundary: args
                .get("risk_boundary")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            require_beliefs: args
                .get("require_beliefs")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            plan_first: args
                .get("plan_first")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            parent_task_id: parent_task_id.clone(),
            source_label: String::new(),
            // Created while working for a person: the goal is theirs too.
            created_via: matches!(actor, RecordActor::Agent(_)).then(|| "agent".to_string()),
            on_behalf_of: on_behalf_of.clone(),
            ..Default::default()
        };
        // Only the host-bound turn context supplies a web destination. Keep
        // an unproven web source as well: it must never fall back elsewhere.
        let context = turn_context(home_dir, actor.agent(), &assigned_to).await;
        let req = if let Some(target) = context.as_ref().and_then(|c| c.webchat_origin.clone()) {
            duduclaw_gateway::goal_create_core::GoalCreateRequest {
                source: Some(("webchat".into(), target)),
                source_origin_proof: context.as_ref().and_then(|c| c.webchat_origin_proof_id.clone()),
                ..req
            }
        } else if let Some(reply) = context.as_ref().and_then(|c| c.reply_channel.as_deref())
            .filter(|reply| reply.split_once(':').is_some_and(|(channel, _)| channel == "webchat"))
        {
            // The web turn exists but binding its session failed. Persist a
            // refused source instead of selecting a proactive destination.
            duduclaw_gateway::goal_create_core::GoalCreateRequest {
                source: Some(("webchat".into(), reply.to_owned())),
                ..req
            }
        } else {
            match context.as_ref().and_then(proven_origin) {
                Some(origin) => duduclaw_gateway::goal_create_core::GoalCreateRequest {
                    source: Some((origin.channel, origin.chat)),
                    source_origin_proof: Some(origin.proof),
                    ..req
                },
                None => req,
            }
        };
        let admission_home = home_dir.to_path_buf();
        let admission_agent = actor.agent().map(str::to_owned);
        let admission = Box::pin(async move {
            let actor = match admission_agent.as_deref() {
                Some(agent) => RecordActor::Agent(agent),
                None => RecordActor::Operator("operator"),
            };
            admit_background_caller(&admission_home, actor, "tasks_create").await
        });
        return match Box::pin(duduclaw_gateway::goal_create_core::create_goal_task_with_admission(
            home_dir, &store, req, admission,
        )).await
        {
            Ok(created) => {
                // The goal already exists. A pause here suppresses only its
                // best-effort wake event, never reports a retryable create failure.
                match admit_background_caller(home_dir, actor, "tasks_create").await {
                    Ok(_admission) => {
                        append_bus_event(home_dir, "task.created", &task_row_to_json(&created.task)).await;
                    }
                    Err(_) => tracing::debug!("goal wake event suppressed by autonomy admission"),
                }
                let mut out = serde_json::json!({
                    "task": task_row_to_json(&created.task),
                    "kind": "goal",
                    "plan_first": created.plan_first,
                });
                if goal_start_paused(home_dir, &created.task.assigned_to) {
                    out["autonomy_paused"] = serde_json::json!(true);
                    out["note"] = serde_json::json!(GOAL_PAUSED_NOTE);
                }
                tool_text(&out.to_string())
            }
            Err(e) => tool_error(&e),
        };
    }

    // ── O4 branch 2: schedule ────────────────────────────────────────────
    // Delegated verbatim to the rails that already own these objects. A cron expression is recurring agent work; an RFC3339 instant is a
    // one-shot wake-up, which the platform models as a reminder (cron rows
    // cannot express "once", and pinning a date into a cron field would
    // silently fire again next year).
    if let Some(spec) = schedule {
        let prompt = args
            .get("description")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(title);
        return match spec {
            crate::mcp_alias::ScheduleSpec::Cron(cron) => {
                let synth = serde_json::json!({
                    "cron": cron,
                    "task": prompt,
                    "name": title,
                    "agent_id": assigned_to,
                    "notify_channel": args.get("notify_channel"),
                    "notify_chat_id": args.get("notify_chat_id"),
                    "notify_thread_id": args.get("notify_thread_id"),
                    "cron_timezone": args.get("cron_timezone"),
                });
                Box::pin(handle_schedule_task_for_actor(&synth, home_dir, actor)).await
            }
            crate::mcp_alias::ScheduleSpec::Once(at) => {
                // The one-shot rail needs somewhere to deliver the result —
                // it runs detached, long after this call returned. RM-124: in
                // a WebChat turn with no target named, that is the origin
                // conversation (gateway-attested, bound to the acting
                // employee); a model-supplied `webchat` target is refused.
                let scheduled_target = if assigned_to == "default" {
                    resolve_main_agent_name(home_dir).await
                } else {
                    assigned_to.clone()
                };
                // H1: only the gateway's live turn context supplies a
                // default; the process environment is never consulted.
                let context = turn_context(home_dir, actor.agent(), &scheduled_target).await;
                let target = match resolve_turn_notify_target(
                    args, actor.agent(), &scheduled_target, context.as_ref(),
                ) {
                    Ok(target) => target,
                    Err(message) => return tool_error(&message),
                };
                if target.delivery() == Delivery::Nowhere {
                    return tool_error(
                        "a one-shot schedule (RFC3339 instant) also needs notify_channel and \
                         notify_chat_id — the wake-up runs detached and has nowhere to reply. \
                         一次性排程需要通知管道（notify_channel 與 notify_chat_id），否則結果無處可送；\
                         在支援的聊天通道或 WebChat 對話中建立時會自動回到該對話。",
                    );
                }
                // The origin conversation is never passed as an argument: the
                // reminder rail re-derives it from the same gateway turn
                // context and refuses a supplied `webchat` target.
                let (channel, chat) = if args.get("notify_channel").and_then(Value::as_str)
                    .is_some_and(|value| !value.trim().is_empty()) {
                    (target.channel, target.chat)
                } else { (None, None) };
                let synth = serde_json::json!({
                    "time": at,
                    "mode": "agent_callback",
                    "prompt": prompt,
                    "agent_id": assigned_to,
                    "channel": channel,
                    "chat_id": chat,
                });
                Box::pin(handle_create_reminder(&synth, home_dir, actor)).await
            }
        };
    }

    let tags = args
        .get("tags")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let store = match duduclaw_gateway::task_store::TaskStore::open(home_dir) {
        Ok(s) => s,
        Err(e) => return tool_error(&format!("open task store: {e}")),
    };

    let mut row = duduclaw_gateway::task_store::TaskRow::new(
        uuid::Uuid::new_v4().to_string(),
        title.to_string(),
        description,
        priority,
        assigned_to.clone(),
        default_agent.to_string(),
    );
    row.tags = tags;
    row.parent_task_id = parent_task_id;
    row.created_via = matches!(actor, RecordActor::Agent(_)).then(|| "agent".to_string());
    row.on_behalf_of = on_behalf_of;

    // G1 durable dispatch options. `depends_on` accepts a JSON array or a
    // comma-separated list of task ids; when any dispatch option is present the
    // task enters the durable `pending` lifecycle instead of the board `todo`.
    let depends_on: Vec<String> = match args.get("depends_on") {
        Some(serde_json::Value::Array(a)) => a
            .iter()
            .filter_map(|v| v.as_str())
            .map(String::from)
            .collect(),
        Some(serde_json::Value::String(s)) => s
            .split(',')
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect(),
        _ => Vec::new(),
    };
    let goal_mode = args
        .get("goal_mode")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let acceptance_criteria = args
        .get("acceptance_criteria")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(String::from);
    let durable = args
        .get("durable")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !depends_on.is_empty() {
        // Fail-closed dependency validation: every dep must exist (an unknown
        // id would gate the task forever) and must not close a cycle.
        for dep in &depends_on {
            if let Err(refusal) = check_a2a_task_access(home_dir, &store, actor, dep).await {
                return refusal;
            }
            match store.get_task(dep).await {
                Ok(Some(_)) => {}
                Ok(None) => return tool_error(&format!("depends_on task not found: {dep}")),
                Err(e) => return tool_error(&format!("validate depends_on: {e}")),
            }
        }
        let edges = match store.depends_edges().await {
            Ok(e) => e,
            Err(e) => return tool_error(&format!("validate depends_on: {e}")),
        };
        if duduclaw_gateway::task_store::introduces_dependency_cycle(&edges, &row.id, &depends_on) {
            return tool_error(
                "dependency cycle rejected: the task would (transitively) depend on itself",
            );
        }
        row.depends_on = serde_json::to_string(&depends_on).unwrap_or_else(|_| "[]".into());
    }
    // G8: link the task to a goal. Fail-closed — the goal must exist so the
    // why-chain injection never dangles.
    if let Some(goal_id) = args
        .get("goal_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        match store.get_goal(goal_id).await {
            Ok(Some(_)) => row.goal_id = Some(goal_id.to_string()),
            Ok(None) => return tool_error(&format!("goal not found: {goal_id}")),
            Err(e) => return tool_error(&format!("validate goal_id: {e}")),
        }
    }
    if goal_mode {
        row.goal_mode = true;
        row.acceptance_criteria = acceptance_criteria;
    }
    if let Some(mr) = args.get("max_retries").and_then(|v| v.as_i64()) {
        row.max_retries = mr.clamp(0, 100);
    }
    // Durable lifecycle when any dispatch feature is requested.
    if durable || goal_mode || !depends_on.is_empty() {
        row.status = "pending".into();
    }

    #[cfg(test)]
    if let Ok(barrier) = TASK_CREATE_BEFORE_COMMIT.try_with(Clone::clone) {
        barrier.wait().await;
        barrier.wait().await;
    }
    let _admission = match admit_background_caller(home_dir, actor, "tasks_create").await {
        Ok(guard) => guard,
        Err(reason) => return tool_error(&reason),
    };
    if let Err(message) = validate_created_task_assignee(home_dir, &row.assigned_to, implicit_operator_task) {
        return tool_error(message);
    }
    if !implicit_operator_assignee(home_dir, &row.assigned_to, implicit_operator_task)
        && let Err(refusal) = duduclaw_gateway::entry_gate::check_task_assignee(home_dir, &row.assigned_to) {
        return tool_error(&format!(
            "Task creation refused: the target employee's settings are broken or unavailable. An administrator must fix them before this employee can accept work.\n{}",
            refusal.user_text("mcp:tasks_create", Some("en"), "tasks-create"),
        ));
    }
    if let Err(e) = store.insert_task(&row).await {
        return tool_error(&format!("insert task: {e}"));
    }


    // Record activity
    append_activity(
        &store,
        "task_created",
        default_agent,
        Some(&row.id),
        &format!("Created task: {}", row.title),
        None,
    )
    .await;
    // If the task was assigned to someone else, also record task_assigned
    if assigned_to != default_agent {
        append_activity(
            &store,
            "task_assigned",
            default_agent,
            Some(&row.id),
            &format!("Assigned to {}: {}", assigned_to, row.title),
            None,
        )
        .await;
    }

    append_bus_event(home_dir, "task.created", &task_row_to_json(&row)).await;

    tool_text(&serde_json::json!({ "task": task_row_to_json(&row) }).to_string())
}

/// The `tasks_update` checks that apply only to an AI-employee caller
/// (operators pass). Each refusal rejects the whole call and is audited.
///
/// - Record relationship: a caller that is not the task's `assigned_to`,
///   `claimed_by` or `created_by` must pass [`check_record_change_allowed`]
///   against the current `assigned_to`; taking somebody else's task for
///   yourself (`assigned_to` = caller) needs that relationship whoever created
///   the task.
/// - Goal text freeze: on a goal_mode task `title` / `description` are the
///   goal the judge reads, frozen like `acceptance_criteria`.
/// - Reserved control tags (`outcome:` / `grant:` / `auto-research`, see
///   [`is_reserved_task_tag`]) must stay exactly as they are, in order.
pub(crate) async fn check_task_update_by_employee(
    home_dir: &Path,
    actor: RecordActor<'_>,
    current: &duduclaw_gateway::task_store::TaskRow,
    args: &Value,
) -> std::result::Result<(), Value> {
    if !a2a_task_access_allowed(home_dir, actor, &current.id, Some(current)) {
        return Err(tool_error("permission denied"));
    }
    if current.a2a_owner.is_some()
        && (args.get("assigned_to").is_some_and(|v| v.as_str() != Some(current.assigned_to.as_str()))
            || args.get("parent_task_id").is_some())
    {
        return Err(tool_error("permission denied"));
    }
    let Some(me) = actor.agent() else {
        return Ok(());
    };
    let task_id = current.id.as_str();
    let owner = current.assigned_to.as_str();
    check_actor_identity(home_dir, actor, owner, "tasks_update").map_err(|r| tool_error(&r))?;
    let is_party =
        owner == me || current.claimed_by.as_deref() == Some(me) || current.created_by == me;
    let takes_for_self = args
        .get("assigned_to")
        .and_then(|v| v.as_str())
        .is_some_and(|new_owner| new_owner.trim() == me && !owner.is_empty() && owner != me);
    if !is_party || takes_for_self {
        check_record_change_allowed(home_dir, actor, owner, "tasks_update", RecordKind::Task)
            .await
            .map_err(|r| tool_error(&r))?;
    }
    if current.goal_mode {
        if let Some(field) = ["title", "description"]
            .into_iter()
            .find(|f| args.get(*f).is_some())
        {
            audit_record_refused(
                home_dir,
                me,
                "tasks_update",
                owner,
                "goal_contract_frozen",
                &[
                    ("task_id", serde_json::json!(task_id)),
                    ("field", serde_json::json!(field)),
                ],
            );
            return Err(tool_error(&format!(
                "{field} on a goal_mode task is the goal the judge reads and is frozen at \
                 creation time; only an operator can change it, from the dashboard — not via this tool"
            )));
        }
    }
    // The store applies `tags` only as a string, so any other shape changes
    // nothing and is not compared.
    if let Some(new_tags) = args.get("tags").and_then(|v| v.as_str()) {
        let before = reserved_task_tags(&current.tags);
        let after = reserved_task_tags(new_tags);
        if before != after {
            audit_record_refused(
                home_dir,
                me,
                "tasks_update",
                owner,
                "reserved_tag_change",
                &[
                    ("task_id", serde_json::json!(task_id)),
                    ("before", serde_json::json!(before)),
                    ("after", serde_json::json!(after)),
                ],
            );
            return Err(tool_error(RESERVED_TAG_REFUSAL));
        }
    }
    Ok(())
}

fn task_reassignment_error(refusal: duduclaw_gateway::entry_gate::EntryRefusal) -> Value {
    tool_error(&format!(
        "Task reassignment refused: the target employee's settings are broken or unavailable. An administrator must fix them before this employee can accept work.\n{}",
        refusal.user_text("mcp:tasks_update", Some("en"), "tasks-update"),
    ))
}

/// Add the config gate only; callers retain their existing roster and access checks.
fn task_reassignment_refusal(home: &Path, current: &str, dest: &str) -> Option<Value> {
    if dest.is_empty() || dest == current { return None; }
    duduclaw_gateway::entry_gate::check_task_assignee(home, dest).err().map(task_reassignment_error)
}

/// Update a task board row. An AI-employee caller additionally passes
/// [`check_task_update_by_employee`]; the acceptance-criteria freeze applies
/// to every MCP caller.
pub(crate) async fn handle_tasks_update(
    args: &Value,
    home_dir: &Path,
    actor: RecordActor<'_>,
) -> Value {
    let caller = actor.id();
    let task_id = args.get("task_id").and_then(|v| v.as_str()).unwrap_or("");
    if task_id.is_empty() {
        return tool_error("task_id is required");
    }
    // A goal's run limit is fixed when it is created.
    if args.get("timeout_secs").is_some_and(|v| !v.is_null()) {
        return tool_error("timeout_secs can only be set when a goal is created");
    }
    let store = match duduclaw_gateway::task_store::TaskStore::open(home_dir) {
        Ok(s) => s,
        Err(e) => return tool_error(&format!("open task store: {e}")),
    };
    // Every gate below judges the row as it is now; an unreadable row is
    // refused rather than updated blind.
    let current = match store.get_task(task_id).await {
        Ok(Some(t)) => t,
        Ok(None) => return tool_error(&format!("task not found: {task_id}")),
        Err(e) => return tool_error(&format!("update task: {e}")),
    };
    // Updating work must not erase the current non-Admin human origin by
    // editing a background/other person's row. The model cannot overwrite
    // the task's authority carrier; require the same origin instead.
    let principal = host_on_behalf_of(home_dir, caller);
    match duduclaw_gateway::on_behalf_of::access::requires_main_restriction(
        home_dir, principal.as_deref(),
    ) {
        Ok(true) if current.on_behalf_of != principal => {
            return tool_error("無法保留這項變更的交辦人權限，請建立新的任務交辦。");
        }
        Err(reason) => return tool_error(&reason),
        _ => {}
    }
    let target = args.get("assigned_to").and_then(|v| v.as_str())
        .map(str::trim).unwrap_or(&current.assigned_to);
    for authority in [principal.as_deref(), current.on_behalf_of.as_deref()] {
        if let Err(reason) = duduclaw_gateway::on_behalf_of::access::check_main_target_for(
            home_dir, authority, target, duduclaw_gateway::on_behalf_of::access::MainUse::Assign,
        ).await {
            return tool_error(&reason);
        }
    }
    // ── H9-G goal contract freeze (harness-borrowings 2026-08 WP-D) ──────
    // An agent-identity caller may never modify the acceptance criteria of a
    // goal_mode task through this MCP tool — the contract is frozen into
    // `acceptance_criteria_baseline` at goal-creation time and the judge
    // reads that column, never this one. Only the dashboard/operator RPC
    // path (`handlers.rs::handle_tasks_update`, Operator-ACL-gated) may still
    // edit the mutable `acceptance_criteria` copy. Checked BEFORE building
    // `fields` so the whole call fails closed (never silently drops just
    // this one key and proceeds with the rest) — same fail-closed posture as
    // every other security gate in this file (coding convention 4).
    if args.get("acceptance_criteria").is_some() && current.goal_mode {
        duduclaw_security::audit::append_tool_call_with_extras(
            home_dir,
            caller,
            "tasks_update",
            &format!(
                "denied: agent attempted to modify frozen acceptance_criteria on goal_mode task {task_id}"
            ),
            false,
            &[
                ("task_id", serde_json::json!(task_id)),
                ("field", serde_json::json!("acceptance_criteria")),
                ("reason", serde_json::json!("goal_contract_frozen")),
            ],
        );
        return tool_error(
            "acceptance_criteria on a goal_mode task is frozen at creation time; only an \
             operator can change it, from the dashboard — not via this tool",
        );
    }
    let cost_cap_cents = match duduclaw_gateway::goal_create_core::parse_cost_cap_cents(args) {
        Ok(cap) => cap,
        Err(e) => return tool_error(&e),
    };
    let employee_default_cap = if cost_cap_cents.is_some() && actor.agent().is_some() {
        match duduclaw_gateway::goal_loop::GoalLoopConfig::cost_cap_default_from_home(home_dir) {
            Ok(cap) => Some(cap),
            Err(e) => return tool_error(&e),
        }
    } else {
        None
    };
    if let Some(cap) = cost_cap_cents {
        if !current.goal_mode {
            return tool_error("cost_cap_cents is only supported for goals");
        }
        let old_cap = current.cost_cap_cents.unwrap_or(employee_default_cap.unwrap_or(0));
        if actor.agent().is_some() && old_cap > 0 && cap > old_cap {
            return tool_error("only an operator can raise a goal cost ceiling");
        }
    }
    if let Err(refusal) = check_task_update_by_employee(home_dir, actor, &current, args).await {
        return refusal;
    }
    // Build fields map — only pass through allowed fields
    let mut fields = serde_json::Map::new();
    for k in ["title", "description", "priority", "tags", "cost_cap_cents"] {
        if let Some(v) = args.get(k) {
            fields.insert(k.into(), v.clone());
        }
    }
    // ── WP21 C3: reassignment goes through the same delegation gate as
    // tasks_create. `tasks_claim` remains the unconditional self-take path —
    // this branch only fires when the caller is reassigning to *someone else*.
    if let Some(new_owner) = args.get("assigned_to").and_then(|v| v.as_str()) {
        let new_owner = new_owner.trim();
        if let Err(message) = duduclaw_core::agent_seats::validate_task_assignee(home_dir, Some(new_owner)) {
            return duduclaw_gateway::entry_gate::malformed_assignee_refusal(home_dir, new_owner)
                .map(task_reassignment_error).unwrap_or_else(|| tool_error(message));
        }
        if !is_valid_agent_id(new_owner) {
            return tool_error(&format!(
                "assigned_to must be a valid agent id (lowercase alphanumeric + hyphens), got: {new_owner}"
            ));
        }
        if new_owner != caller {
            if let Err(reason) =
                super::delegation::check_assignment_delegation_allowed(home_dir, caller, new_owner, "tasks_update").await
            {
                return tool_error(&reason);
            }
        }
        if let Some(refusal) = task_reassignment_refusal(home_dir, &current.assigned_to, new_owner) {
            return refusal;
        }
        fields.insert(
            "assigned_to".into(),
            serde_json::Value::String(new_owner.to_string()),
        );
    }
    // depends_on rewiring: accept JSON array or comma-separated ids, verify
    // every dep exists (fail-closed), and normalize to the stored JSON form.
    // The store itself rejects dependency cycles (`introduces_dependency_cycle`).
    if let Some(deps_val) = args.get("depends_on") {
        let deps: Vec<String> = match deps_val {
            serde_json::Value::Array(a) => a
                .iter()
                .filter_map(|v| v.as_str())
                .map(String::from)
                .collect(),
            serde_json::Value::String(s) => s
                .split(',')
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect(),
            _ => return tool_error("depends_on must be a JSON array or comma-separated ids"),
        };
        for dep in &deps {
            if let Err(refusal) = check_a2a_task_access(home_dir, &store, actor, dep).await {
                return refusal;
            }
            match store.get_task(dep).await {
                Ok(Some(_)) => {}
                Ok(None) => return tool_error(&format!("depends_on task not found: {dep}")),
                Err(e) => return tool_error(&format!("validate depends_on: {e}")),
            }
        }
        let deps_json = serde_json::to_string(&deps).unwrap_or_else(|_| "[]".into());
        fields.insert("depends_on".into(), serde_json::Value::String(deps_json));
    }
    if fields.is_empty() {
        return tool_error("no fields to update");
    }
    let _admission = match admit_background_caller(home_dir, actor, "tasks_update").await {
        Ok(guard) => guard,
        Err(reason) => return tool_error(&reason),
    };
    if let Err(message) = duduclaw_core::agent_seats::validate_task_assignee(
        home_dir, fields.get("assigned_to").and_then(Value::as_str),
    ) {
        return fields.get("assigned_to").and_then(Value::as_str)
            .and_then(|dest| duduclaw_gateway::entry_gate::malformed_assignee_refusal(home_dir, dest))
            .map(task_reassignment_error).unwrap_or_else(|| tool_error(message));
    }
    if let Some(dest) = fields.get("assigned_to").and_then(Value::as_str) {
        if let Some(refusal) = task_reassignment_refusal(home_dir, &current.assigned_to, dest) {
            return refusal;
        }
    }
    super::workflow_operation::effect_start();
    let updated = match store
        .update_task_with_cost_policy(task_id, &Value::Object(fields), employee_default_cap)
        .await
    {
        Ok(Some(r)) => r,
        Ok(None) => return tool_error(&format!("task not found: {task_id}")),
        Err(e) => return tool_error(&format!("update task: {e}")),
    };
    // A successful SQLite write is confirmed by exact readback before receipt.
    if let Ok(Some(readback)) = store.get_task(task_id).await {
        let expected = task_row_to_json(&updated);
        let observed = task_row_to_json(&readback);
        if expected == observed {
            super::workflow_operation::effect_committed(serde_json::json!({
                "adapter": "tasks_update",
                "adapter_version": 1,
                "task_id": task_id,
                "row": observed,
                "row_hash": duduclaw_gateway::approval::payload_hash(&expected)
            }));
        }
    }
    append_bus_event(home_dir, "task.updated", &task_row_to_json(&updated)).await;
    tool_text(&serde_json::json!({ "task": task_row_to_json(&updated) }).to_string())
}

/// Claim a task board row.
///
/// An unassigned task, or one assigned to the caller, claims exactly as
/// before. A task assigned to another employee is that employee's record:
/// claiming it needs [`check_record_change_allowed`] against the assignee,
/// checked before the atomic claim so a refused caller never holds the lease.
pub(crate) async fn handle_tasks_claim(
    args: &Value,
    home_dir: &Path,
    actor: RecordActor<'_>,
) -> Value {
    let default_agent = actor.id();
    let task_id = args.get("task_id").and_then(|v| v.as_str()).unwrap_or("");
    if task_id.is_empty() {
        return tool_error("task_id is required");
    }
    if !is_valid_agent_id(default_agent) {
        return tool_error("invalid caller agent id");
    }
    let store = match duduclaw_gateway::task_store::TaskStore::open(home_dir) {
        Ok(s) => s,
        Err(e) => return tool_error(&format!("open task store: {e}")),
    };
    if let Err(refusal) = check_a2a_task_access(home_dir, &store, actor, task_id).await {
        return refusal;
    }
    let mut employee_assignee = None;
    if let Some(me) = actor.agent() {
        match store.get_task(task_id).await {
            Ok(Some(t)) => {
                if let Err(reason) =
                    check_actor_identity(home_dir, actor, &t.assigned_to, "tasks_claim")
                {
                    return tool_error(&reason);
                }
                if !t.assigned_to.is_empty() && t.assigned_to != me {
                    if let Err(reason) = check_record_change_allowed(
                        home_dir,
                        actor,
                        &t.assigned_to,
                        "tasks_claim",
                        RecordKind::Task,
                    )
                    .await
                    {
                        return tool_error(&reason);
                    }
                }
                employee_assignee = Some(t.assigned_to);
            }
            Ok(None) => return tool_error(&format!("task not found: {task_id}")),
            Err(e) => return tool_error(&format!("claim task: {e}")),
        }
    }

    // G1 durable claim: try the atomic compare-and-set first (only one worker
    // can win a `pending` task, and the claim stamps a lease so a crashed worker
    // is reclaimable). Fall back to the legacy unconditional claim for
    // pre-G1 board tasks (`todo` status, no lease) so existing flows keep working.
    let now = chrono::Utc::now();
    let now_s = now.to_rfc3339();
    let lease = (now
        + chrono::Duration::seconds(duduclaw_gateway::dispatch_engine::DEFAULT_LEASE_SECS))
    .to_rfc3339();
    let _admission = match admit_background_caller(home_dir, actor, "tasks_claim").await {
        Ok(guard) => guard,
        Err(reason) => return tool_error(&reason),
    };
    if let Some(current) = employee_assignee.as_deref() {
        if let Some(refusal) = task_reassignment_refusal(home_dir, current, default_agent) {
            return refusal;
        }
    }
    match store
        .atomic_claim(task_id, default_agent, &now_s, &lease)
        .await
    {
        Ok(duduclaw_gateway::task_store::ClaimOutcome::Claimed) => {}
        Ok(duduclaw_gateway::task_store::ClaimOutcome::BlockedByDeps(unmet)) => {
            // Dependency gate is enforced inside the claim transaction itself
            // (fail-closed); surface the unmet ids so the agent knows what to
            // wait for instead of retrying blindly.
            return tool_error(&format!(
                "task not claimable: {task_id} is blocked by unfinished dependencies [{}] — claim them first or wait until they are done",
                unmet.join(", ")
            ));
        }
        Ok(duduclaw_gateway::task_store::ClaimOutcome::NotClaimable) => {
            // Not a claimable durable (`pending`, unclaimed) task. Distinguish
            // "already taken" from "legacy board task" so we don't silently steal.
            // Legacy fallback is restricted to UNASSIGNED todo tasks (or ones
            // already assigned to the caller) — a todo task assigned to another
            // agent must not be silently re-assigned to the claimer.
            match store.get_task(task_id).await {
                Ok(Some(t))
                    if t.status == "todo"
                        && (t.assigned_to.is_empty() || t.assigned_to == default_agent) =>
                {
                    let fields = serde_json::json!({
                        "assigned_to": default_agent,
                        "status": "in_progress",
                    });
                    if let Err(e) = store.update_task(task_id, &fields).await {
                        return tool_error(&format!("claim task: {e}"));
                    }
                }
                Ok(Some(t)) => {
                    return tool_error(&format!(
                        "task not claimable: {task_id} is '{}' (assigned_to={:?}, claimed_by={:?})",
                        t.status, t.assigned_to, t.claimed_by
                    ));
                }
                Ok(None) => return tool_error(&format!("task not found: {task_id}")),
                Err(e) => return tool_error(&format!("claim task: {e}")),
            }
        }
        Err(e) => return tool_error(&format!("claim task: {e}")),
    }
    let updated = match store.get_task(task_id).await {
        Ok(Some(r)) => r,
        Ok(None) => return tool_error(&format!("task not found: {task_id}")),
        Err(e) => return tool_error(&format!("claim task: {e}")),
    };
    append_activity(
        &store,
        "task_assigned",
        default_agent,
        Some(task_id),
        &format!("{} claimed task: {}", default_agent, updated.title),
        None,
    )
    .await;
    append_bus_event(home_dir, "task.updated", &task_row_to_json(&updated)).await;
    // G1: leased claims must heartbeat — tell the agent explicitly, in the
    // claim response itself, or a long task gets reclaimed as a zombie.
    let mut resp = serde_json::json!({ "task": task_row_to_json(&updated) });
    if updated.lease_expires_at.is_some() {
        resp["lease_note"] = serde_json::Value::String(
            "This claim is leased. For long-running work, call tasks_renew (same task_id) every few minutes; an unrenewed lease expires and the task is reclaimed and re-dispatched.".to_string(),
        );
    }
    tool_text(&resp.to_string())
}

/// G1: explicit lease heartbeat for external agent processes that claimed a
/// task via `tasks_claim`. Extends the lease by one full window; only the
/// claiming agent can renew (`claimed_by` guard in the store — fail-closed).
pub(crate) async fn handle_tasks_renew(
    args: &Value,
    home_dir: &Path,
    default_agent: &str,
) -> Value {
    let task_id = args.get("task_id").and_then(|v| v.as_str()).unwrap_or("");
    if task_id.is_empty() {
        return tool_error("task_id is required");
    }
    if !is_valid_agent_id(default_agent) {
        return tool_error("invalid caller agent id");
    }
    let store = match duduclaw_gateway::task_store::TaskStore::open(home_dir) {
        Ok(s) => s,
        Err(e) => return tool_error(&format!("open task store: {e}")),
    };
    if let Err(refusal) = check_a2a_task_access(
        home_dir, &store, RecordActor::Agent(default_agent), task_id,
    ).await {
        return refusal;
    }
    let now = chrono::Utc::now();
    let new_expiry = (now
        + chrono::Duration::seconds(duduclaw_gateway::dispatch_engine::DEFAULT_LEASE_SECS))
    .to_rfc3339();
    match store
        .renew_lease(task_id, default_agent, &new_expiry, &now.to_rfc3339())
        .await
    {
        Ok(true) => {}
        Ok(false) => {
            return tool_error(&format!(
                "lease not renewable: {task_id} is not an in_progress task claimed by {default_agent}"
            ));
        }
        Err(e) => return tool_error(&format!("renew lease: {e}")),
    }
    match store.get_task(task_id).await {
        Ok(Some(t)) => tool_text(&serde_json::json!({ "task": task_row_to_json(&t) }).to_string()),
        Ok(None) => tool_error(&format!("task not found: {task_id}")),
        Err(e) => tool_error(&format!("renew lease: {e}")),
    }
}

#[cfg(test)]
mod criteria_tag_tests {
    use super::*;

    /// WP-G2: the MCP / bus copy of a ledger goal's reply carries no raw
    /// `<criteria_status>` tag; a task without a ledger is untouched.
    #[test]
    fn task_row_to_json_strips_the_criteria_tag_only_for_ledger_goals() {
        let mut r = duduclaw_gateway::task_store::TaskRow::new(
            "t".into(),
            "g".into(),
            String::new(),
            "medium".into(),
            "a".into(),
            "s".into(),
        );
        let tagged = "完成\n<criteria_status>[]</criteria_status>";
        r.result_summary = Some(tagged.into());
        assert_eq!(task_row_to_json(&r)["result_summary"], tagged);
        r.criteria_ledger = Some("{}".into());
        assert_eq!(task_row_to_json(&r)["result_summary"], "完成");
    }
}

/// The round information the gateway put in this MCP server's environment
/// ([`duduclaw_core::ENV_TASK_ID`], the same host-provided task id F5-D uses
/// for approval cards). `None` only when the variable is absent; a value that
/// is not valid Unicode comes back as an empty string, which
/// [`resolve_parent`] refuses (H3-1: present-but-damaged is never read as
/// "no round"; `duduclaw_core::host_task_id` would read it as absent).
fn round_env_from_process() -> Option<String> {
    crate::mcp_isolation_identity::var_os(duduclaw_core::ENV_TASK_ID).map(|v| v.into_string().unwrap_or_default())
}

/// A round value the host could have written: the same rule the gateway
/// applies before setting it (`duduclaw_core::is_valid_agent_id`).
fn round_value_well_formed(v: &str) -> bool {
    duduclaw_core::is_valid_agent_id(v)
}

/// The parent a new task gets (P2-A H-2 / S-M2, third review M3-4 / H3-1).
///
/// - `round_env` is the gateway's round information. Absent (`None`): no
///   round is known (no goal round, a Bash-started server, or the Grok
///   runtime) and the old rule applies. Present but empty or
///   malformed: refused — a damaged value is not read as "no round".
/// - Present and naming a task the caller works on (assignee or claimer)
///   that belongs to a continuous-responsibility run's tree: that task is the
///   default parent, and a `parent_task_id` the model gives must be that
///   task or one of its descendants, otherwise the call is refused (a task
///   cannot be hung outside the run to escape its cost cap or its stop).
/// - A signed A2A executor's round always becomes the default parent, and
///   an explicit parent must remain inside its tree so the owner is inherited.
/// - Other ordinary goal rounds or heartbeat wake-ups keep the old rule.
/// - Old rule: a model-given `parent_task_id` needs a relationship to the
///   parent (assignee, claimer, creator, or the delegation predicate against
///   the parent's assignee).
/// - Operators keep ordinary parents; A2A parents require a verified worker.
/// - An employee cannot hang more than `MAX_CHILDREN_PER_TASK` open sub-tasks
///   under one task.
///
/// Known dependency: an employee that can rewrite the `env` of its own MCP
/// server entry could drop the variable entirely; closing that is the
/// platform-level freeze of the `.mcp.json` duduclaw entry, not this check.
pub(crate) async fn resolve_parent(
    home_dir: &Path,
    actor: RecordActor<'_>,
    args: &Value,
    round_env: Option<&str>,
) -> std::result::Result<Option<String>, Value> {
    let parent = resolve_parent_inner(home_dir, actor, args, round_env).await?;
    if let (Some(p), Some(_)) = (parent.as_deref(), actor.agent()) {
        let store = duduclaw_gateway::task_store::TaskStore::open(home_dir)
            .map_err(|e| tool_error(&format!("open task store: {e}")))?;
        let n = store
            .child_count(p)
            .await
            .map_err(|e| tool_error(&format!("count sub-tasks: {e}")))?;
        if n >= duduclaw_gateway::task_store::MAX_CHILDREN_PER_TASK {
            return Err(tool_error(&format!(
                "tasks_create 遭拒：任務 {p} 底下已有 {n} 個尚未結束的子任務，達到上限。"
            )));
        }
    }
    Ok(parent)
}

async fn resolve_parent_inner(
    home_dir: &Path,
    actor: RecordActor<'_>,
    args: &Value,
    round_env: Option<&str>,
) -> std::result::Result<Option<String>, Value> {
    let requested = args
        .get("parent_task_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_string);
    let store = duduclaw_gateway::task_store::TaskStore::open(home_dir)
        .map_err(|e| tool_error(&format!("open task store: {e}")))?;
    if let Some(parent) = requested.as_deref() {
        check_a2a_task_access(home_dir, &store, actor, parent).await?;
    }
    let Some(caller) = actor.agent().map(str::trim).filter(|c| !c.is_empty()) else {
        return Ok(requested);
    };
    // The round this call runs in, only when it is the caller's own task in a
    // responsibility run's tree; `None` means the old rule applies.
    let run_round = match round_env {
        None => None,
        Some(r) if !round_value_well_formed(r) => {
            return Err(tool_error(
                "tasks_create 遭拒：這一輪的執行資訊不完整或格式不對，新任務沒有建立。",
            ));
        }
        Some(r) => match store.get_task(r).await {
            Ok(Some(t))
                if t.assigned_to == caller || t.claimed_by.as_deref() == Some(caller) =>
            {
                if t.a2a_owner.is_some() {
                    check_a2a_task_access(home_dir, &store, actor, &t.id).await?;
                    return match requested {
                        None => Ok(Some(t.id)),
                        Some(parent) => {
                            if parent != t.id && !store.is_descendant_of(&parent, &t.id).await
                                .map_err(|_| tool_error("permission denied"))?
                            {
                                return Err(tool_error("permission denied"));
                            }
                            Ok(Some(parent))
                        }
                    };
                }
                let in_run = store
                    .in_occurrence_tree(&t.id)
                    .await
                    .map_err(|e| tool_error(&format!("check round: {e}")))?;
                in_run.then_some(t.id)
            }
            // Not this caller's task (a team role member, a reassigned task):
            // the old rule. Runs are always solo, so this is never a run.
            Ok(Some(_)) => None,
            // The host named a round that cannot be read: refuse rather
            // than create a task outside it.
            Ok(None) => {
                return Err(tool_error(
                    "tasks_create 遭拒：無法確認這一輪執行的是哪個任務，新任務沒有建立。",
                ));
            }
            Err(e) => return Err(tool_error(&format!("open round task: {e}"))),
        },
    };
    if let Some(round) = run_round {
        return match requested {
            None => Ok(Some(round)),
            Some(p) if p == round => Ok(Some(p)),
            Some(p) => match store.is_descendant_of(&p, &round).await {
                Ok(true) => Ok(Some(p)),
                Ok(false) => Err(tool_error(&format!(
                    "tasks_create 遭拒：這一輪執行的是持續任務的任務 {round}，新任務只能掛在它底下（parent_task_id 必須是它或它的子任務）。"
                ))),
                Err(e) => Err(tool_error(&format!("check parent: {e}"))),
            },
        };
    }
    // Old rule: the parent the model gave, if any, after the relationship
    // check. A task created this way during a run is outside the run's tree
    // unless the parent named is in it (`tasks_created_without_round_information`).
    let Some(parent_id) = requested else {
        return Ok(None);
    };
    let parent = match store.get_task(&parent_id).await {
        Ok(Some(p)) => p,
        Ok(None) => return Err(tool_error("tasks_create 遭拒：找不到指定的上層任務。")),
        Err(e) => return Err(tool_error(&format!("open parent task: {e}"))),
    };
    let related = [
        Some(&parent.assigned_to),
        parent.claimed_by.as_ref(),
        Some(&parent.created_by),
    ]
    .into_iter()
    .flatten()
    .any(|who| who.trim() == caller);
    if !related {
        check_record_change_allowed(
            home_dir,
            actor,
            &parent.assigned_to,
            "tasks_create",
            RecordKind::Task,
        )
        .await
        .map_err(|reason| tool_error(&reason))?;
    }
    Ok(Some(parent_id))
}

#[cfg(test)]
tokio::task_local! {
    static TASK_CREATE_BEFORE_COMMIT: std::sync::Arc<tokio::sync::Barrier>;
}

#[cfg(test)]
mod cost_cap_tests {
    use super::*;

    fn parsed(value: &Value) -> Value {
        serde_json::from_str(value["content"][0]["text"].as_str().unwrap()).unwrap()
    }

    #[tokio::test]
    async fn tasks_create_cost_cap_validates_and_persists() {
        let home = tempfile::tempdir().unwrap();
        super::super::tests::create_test_agent(&home.path().join("agents"), "bot", "");
        let actor = RecordActor::Operator("bot");
        for cap in [
            serde_json::json!(0),
            serde_json::json!(-1),
            serde_json::json!(1.5),
            serde_json::json!("100"),
            Value::Null,
            serde_json::json!(u64::MAX),
        ] {
            let out = handle_tasks_create(
                &serde_json::json!({"title":"goal","kind":"goal","cost_cap_cents":cap}),
                home.path(),
                actor,
            )
            .await;
            assert_eq!(out["isError"], true, "{out}");
        }
        let out = handle_tasks_create(
            &serde_json::json!({"title":"goal","kind":"goal","cost_cap_cents":100}),
            home.path(),
            actor,
        )
        .await;
        assert_eq!(parsed(&out)["task"]["cost_cap_cents"], 100);
        let plain = handle_tasks_create(
            &serde_json::json!({"title":"task","cost_cap_cents":100}),
            home.path(),
            actor,
        )
        .await;
        assert_eq!(plain["isError"], true);
    }

    #[tokio::test]
    async fn tasks_create_timeout_only_narrows_the_assignee_limit() {
        let home = tempfile::tempdir().unwrap();
        // Employee writes are admitted only for a readable, active profile.
        super::super::tests::create_test_agent(&home.path().join("agents"), "bot", "");
        let agent_path = home.path().join("agents/bot/agent.toml");
        let mut profile = std::fs::read_to_string(&agent_path).unwrap();
        profile.push_str("\n[runtime]\ntimeout_secs = 900\n");
        std::fs::write(agent_path, profile).unwrap();
        for actor in [RecordActor::Agent("bot"), RecordActor::Operator("bot")] {
            let wider = handle_tasks_create(
                &serde_json::json!({"title":"goal","kind":"goal","timeout_secs":901}),
                home.path(),
                actor,
            )
            .await;
            assert_eq!(wider["isError"], true, "no MCP caller widens: {wider}");
        }
        let out = handle_tasks_create(
            &serde_json::json!({"title":"goal","kind":"goal","timeout_secs":900}),
            home.path(),
            RecordActor::Agent("bot"),
        )
        .await;
        assert_eq!(parsed(&out)["task"]["timeout_secs"], 900, "{out}");
        for args in [
            serde_json::json!({"title":"task","timeout_secs":120}),
            serde_json::json!({"title":"goal","kind":"goal","timeout_secs":120,"schedule":"0 9 * * *"}),
            serde_json::json!({"title":"goal","kind":"goal","timeout_secs":10}),
            serde_json::json!({"title":"goal","kind":"goal","timeout_secs":"120"}),
        ] {
            let refused = handle_tasks_create(&args, home.path(), RecordActor::Agent("bot")).await;
            assert_eq!(refused["isError"], true, "{args}");
        }
        // Fixed at creation: an update cannot change it.
        let task_id = parsed(&out)["task"]["id"].as_str().unwrap().to_string();
        let update = handle_tasks_update(
            &serde_json::json!({"task_id": task_id, "timeout_secs": 300}),
            home.path(),
            RecordActor::Agent("bot"),
        )
        .await;
        assert_eq!(update["isError"], true);
    }

    #[tokio::test]
    async fn tasks_create_cost_cap_employee_cannot_widen_or_ignore_bad_config() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("config.toml"), "[goal_loop]\ndefault_cost_cap_cents = 100").unwrap();
        let args = serde_json::json!({"title":"goal","kind":"goal","cost_cap_cents":101});
        let refused = handle_tasks_create(&args, home.path(), RecordActor::Agent("bot")).await;
        assert_eq!(refused["isError"], true);
        std::fs::write(home.path().join("config.toml"), "[goal_loop]\ndefault_cost_cap_cents = 'broken'").unwrap();
        let refused = handle_tasks_create(&args, home.path(), RecordActor::Agent("bot")).await;
        assert_eq!(refused["isError"], true);
    }

    #[tokio::test]
    async fn tasks_update_cost_cap_operator_raises_employee_only_narrows() {
        let home = tempfile::tempdir().unwrap();
        // Employee writes are admitted only for a readable, active profile.
        super::super::tests::create_test_agent(&home.path().join("agents"), "bot", "");
        let store = duduclaw_gateway::task_store::TaskStore::open(home.path()).unwrap();
        let mut task = duduclaw_gateway::task_store::TaskRow::new(
            "capped".into(),
            "goal".into(),
            String::new(),
            "medium".into(),
            "bot".into(),
            "bot".into(),
        );
        task.goal_mode = true;
        task.status = "needs_human".into();
        task.cost_cap_cents = Some(100);
        store.insert_task(&task).await.unwrap();
        let args = serde_json::json!({"task_id":"capped","cost_cap_cents":200});
        let denied = handle_tasks_update(&args, home.path(), RecordActor::Agent("bot")).await;
        assert_eq!(denied["isError"], true);
        let raised = handle_tasks_update(&args, home.path(), RecordActor::Operator("bot")).await;
        assert_eq!(parsed(&raised)["task"]["cost_cap_cents"], 200);
        assert_eq!(parsed(&raised)["task"]["status"], "needs_human");
        let narrowed = handle_tasks_update(
            &serde_json::json!({"task_id":"capped","cost_cap_cents":150}),
            home.path(),
            RecordActor::Agent("bot"),
        )
        .await;
        assert_eq!(parsed(&narrowed)["task"]["cost_cap_cents"], 150);
    }
}

#[cfg(test)]
mod autonomy_commit_tests {
    use super::*;

    #[tokio::test]
    async fn goal_created_while_paused_says_it_will_not_start() {
        let home = tempfile::tempdir().unwrap();
        super::super::tests::create_test_agent(&home.path().join("agents"), "bot", "");
        let args = serde_json::json!({"title":"goal","kind":"goal"});
        let actor = RecordActor::Operator("bot");
        let parsed = |v: &Value| -> Value {
            serde_json::from_str(v["content"][0]["text"].as_str().unwrap()).unwrap()
        };
        let running = parsed(&handle_tasks_create(&args, home.path(), actor).await);
        assert!(running.get("note").is_none(), "{running}");
        assert!(running.get("autonomy_paused").is_none(), "{running}");

        let outcome = duduclaw_core::autonomy_gate::mutate_async(
            home.path(), None,
            Some(duduclaw_core::autonomy_gate::PauseEntry {
                reason: "maintenance".into(), who: "operator".into(),
                at: chrono::Utc::now().to_rfc3339(),
            }),
        ).await;
        assert!(matches!(outcome, duduclaw_core::autonomy_gate::MutationOutcome::Applied(_)));
        let out = handle_tasks_create(&args, home.path(), actor).await;
        assert_ne!(out["isError"], true, "{out}");
        let paused = parsed(&out);
        assert_eq!(paused["kind"], "goal");
        assert!(paused["task"]["id"].is_string(), "the goal exists: {paused}");
        assert_eq!(paused["autonomy_paused"], true);
        assert_eq!(paused["note"], GOAL_PAUSED_NOTE);
        duduclaw_core::autonomy_gate::resume(home.path(), None).unwrap();
        assert!(!goal_start_paused(home.path(), "bot"));
        assert!(!goal_start_paused(home.path(), "missing-employee"), "not a pause");
    }

    #[tokio::test]
    async fn tasks_create_pause_between_check_and_insert_lands_no_task() {
        let home = tempfile::tempdir().unwrap();
        super::super::tests::create_test_agent(&home.path().join("agents"), "worker", "");
        let params = serde_json::json!({"title":"queued work", "durable":true});
        let actor = RecordActor::Agent("worker");
        assert!(check_background_caller(home.path(), actor, "tasks_create").is_ok());
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
        let call = TASK_CREATE_BEFORE_COMMIT.scope(
            barrier.clone(), handle_tasks_create(&params, home.path(), actor),
        );
        let pause = async {
            barrier.wait().await;
            let outcome = duduclaw_core::autonomy_gate::mutate_async(
                home.path(), Some("worker"),
                Some(duduclaw_core::autonomy_gate::PauseEntry {
                    reason: "race".into(), who: "operator".into(),
                    at: chrono::Utc::now().to_rfc3339(),
                }),
            ).await;
            assert!(matches!(outcome, duduclaw_core::autonomy_gate::MutationOutcome::Applied(_)));
            barrier.wait().await;
        };
        let (response, ()) = tokio::time::timeout(
            std::time::Duration::from_secs(10), async { tokio::join!(call, pause) },
        ).await.expect("handler must reach the commit barrier");
        assert_eq!(response["isError"], true);
        assert_eq!(response, tool_error(
            &check_background_caller(home.path(), actor, "tasks_create").unwrap_err(),
        ));
        let store = duduclaw_gateway::task_store::TaskStore::open(home.path()).unwrap();
        assert!(store.list_tasks(None, None, None).await.unwrap().is_empty());
        duduclaw_core::autonomy_gate::resume(home.path(), Some("worker")).unwrap();
        let response = handle_tasks_create(&params, home.path(), actor).await;
        assert_ne!(response["isError"], true, "{response}");
        assert_eq!(store.list_tasks(None, None, None).await.unwrap().len(), 1);
    }
}

/// Finite, immutable grant ids; a missing task grant never means all tasks.
#[cfg(test)]
#[path = "../mcp_collection_isolation_tests.rs"]
mod isolation_collection_tests;

#[cfg(test)]
mod live_assignee_tests {
    use super::*;

    fn employee(home: &Path, id: &str, status: &str) {
        crate::mcp::tests::create_test_agent(&home.join("agents"), id, "");
        let path = home.join("agents").join(id).join("agent.toml");
        let profile = std::fs::read_to_string(&path).unwrap();
        std::fs::write(path, profile.replace("status = \"active\"", &format!("status = \"{status}\""))).unwrap();
    }

    fn assert_unavailable(result: Value) {
        assert_eq!(result["isError"], true, "{result}");
        assert_eq!(result["content"][0]["text"], duduclaw_core::agent_seats::TASK_ASSIGNEE_ERROR_MESSAGE);
    }

    fn assert_missing_caller(result: Value) {
        assert_eq!(result["isError"], true, "{result}");
        let text = result["content"][0]["text"].as_str().unwrap_or("");
        assert!(text.contains("找不到這位員工的設定"), "{result}");
    }

    #[tokio::test]
    async fn mcp_plain_task_preserves_only_implicit_non_employee_operator_owner() {
        let home = tempfile::tempdir().unwrap();
        let actor = RecordActor::Operator("dudu");
        let params = serde_json::json!({"title": "工作"});
        let result = handle_tasks_create(&params, home.path(), actor).await;
        assert_ne!(result["isError"], true, "{result}");
        let store = duduclaw_gateway::task_store::TaskStore::open(home.path()).unwrap();
        let rows = store.list_tasks(None, None, None).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].assigned_to, "dudu");
        // Explicit assignment, goals, and schedules cannot use the implicit
        // operator-owner exception, so each reaches the live-assignee gate.
        for args in [
            serde_json::json!({"title": "工作", "assigned_to": "dudu"}),
            serde_json::json!({"title": "工作", "kind": "goal"}),
            serde_json::json!({"title": "工作", "schedule": "0 9 * * *"}),
        ] {
            assert_unavailable(handle_tasks_create(&args, home.path(), actor).await);
        }
        // An Agent caller is rejected earlier by check_background_caller,
        // before handle_tasks_create reaches validate_created_task_assignee.
        assert_missing_caller(handle_tasks_create(&params, home.path(), RecordActor::Agent("dudu")).await);
        for status in ["deleted", "archived"] {
            employee(home.path(), "dudu", status);
            assert_unavailable(handle_tasks_create(&params, home.path(), actor).await);
        }
        std::fs::write(home.path().join("agents/dudu/agent.toml"), "[agent").unwrap();
        let malformed = handle_tasks_create(&params, home.path(), actor).await;
        let text = malformed["content"][0]["text"].as_str().unwrap();
        assert_eq!(malformed["isError"], true);
        assert!(text.contains("agent_config_unreadable"));
        assert!(!text.contains("agent.toml"));
        std::fs::remove_file(home.path().join("agents/dudu/agent.toml")).unwrap();
        assert_unavailable(handle_tasks_create(&params, home.path(), actor).await);
        assert_eq!(store.list_tasks(None, None, None).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn mcp_create_rechecks_assignee_immediately_before_insert() {
        let home = tempfile::tempdir().unwrap();
        employee(home.path(), "live", "active");
        let params = serde_json::json!({"title": "工作", "assigned_to": "live"});
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
        let call = TASK_CREATE_BEFORE_COMMIT.scope(
            barrier.clone(), handle_tasks_create(&params, home.path(), RecordActor::Operator("live")),
        );
        let delete = async {
            barrier.wait().await;
            employee(home.path(), "live", "deleted");
            barrier.wait().await;
        };
        let (response, ()) = tokio::time::timeout(
            std::time::Duration::from_secs(10), async { tokio::join!(call, delete) },
        ).await.expect("handler must reach the commit barrier");
        assert_unavailable(response);
        let store = duduclaw_gateway::task_store::TaskStore::open(home.path()).unwrap();
        assert!(store.list_tasks(None, None, None).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn mcp_create_rechecks_effective_settings_immediately_before_insert() {
        for explicit in [false, true] {
            let home = tempfile::tempdir().unwrap();
            employee(home.path(), "live", "active");
            let mut params = serde_json::json!({"title": "work"});
            if explicit { params["assigned_to"] = serde_json::json!("live"); }
            let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
            let call = TASK_CREATE_BEFORE_COMMIT.scope(
                barrier.clone(), handle_tasks_create(&params, home.path(), RecordActor::Operator("live")),
            );
            let break_settings = async {
                barrier.wait().await;
                // Keep the employee active so the roster-only check passes.
                std::fs::write(home.path().join("agents/live/agent.toml"),
                    "[agent]\nname='live'\nstatus='active'\n[model]\npreferred='gpt-5.4'\n[runtime]\nprovider='grok'\n").unwrap();
                barrier.wait().await;
            };
            let (response, ()) = tokio::time::timeout(
                std::time::Duration::from_secs(10), async { tokio::join!(call, break_settings) },
            ).await.expect("handler must reach the commit barrier");
            assert_eq!(response["isError"], true, "{response}");
            let text = response["content"][0]["text"].as_str().unwrap();
            assert!(text.starts_with("Task creation refused: "), "{text}");
            assert!(text.contains("model_provider_mismatch"), "{text}");
            let store = duduclaw_gateway::task_store::TaskStore::open(home.path()).unwrap();
            assert!(store.list_tasks(None, None, None).await.unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn mcp_create_accepts_live_and_rejects_unavailable_assignees() {
        let home = tempfile::tempdir().unwrap();
        // Unavailable targets must fail the live gate before department policy
        // can return delegation advice for a target with no department.
        std::fs::write(home.path().join("config.toml"), "[delegation]\npolicy='department'").unwrap();
        employee(home.path(), "live", "active");
        employee(home.path(), "deleted", "deleted");
        employee(home.path(), "archived", "archived");
        employee(home.path(), "unreadable", "active");
        std::fs::write(home.path().join("agents/unreadable/agent.toml"), "[agent").unwrap();
        let actor = RecordActor::Operator("live");
        let result = handle_tasks_create(&serde_json::json!({
            "title": "工作", "assigned_to": "live"
        }), home.path(), actor).await;
        assert_ne!(result["isError"], true, "{result}");
        for id in ["deleted", "archived", "unknown"] {
            assert_unavailable(handle_tasks_create(&serde_json::json!({
                "title": "工作", "assigned_to": id
            }), home.path(), actor).await);
        }
        // Roster/liveness answers distinguish absent employees from configuration errors.
        let unreadable = handle_tasks_create(&serde_json::json!({
            "title": "工作", "assigned_to": "unreadable"
        }), home.path(), actor).await;
        assert_eq!(unreadable["isError"], true, "{unreadable}");
        let text = unreadable["content"][0]["text"].as_str().unwrap();
        assert!(text.starts_with("Task creation refused: the target employee's settings are broken or unavailable."), "{text}");
        assert!(text.contains("agent_config_unreadable"), "{text}");
        assert!(!text.contains("agent.toml"), "{text}");
        let store = duduclaw_gateway::task_store::TaskStore::open(home.path()).unwrap();
        assert_eq!(store.list_tasks(None, None, None).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn mcp_reassign_rejects_deleted_but_other_edits_remain_available() {
        let home = tempfile::tempdir().unwrap();
        employee(home.path(), "live", "active");
        employee(home.path(), "deleted", "deleted");
        let store = duduclaw_gateway::task_store::TaskStore::open(home.path()).unwrap();
        let row = duduclaw_gateway::task_store::TaskRow::new(
            "old".into(), "工作".into(), String::new(), "medium".into(), "deleted".into(), "live".into());
        store.insert_task(&row).await.unwrap();
        let actor = RecordActor::Operator("live");
        assert_unavailable(handle_tasks_update(&serde_json::json!({
            "task_id": "old", "assigned_to": "deleted", "description": "must not write"
        }), home.path(), actor).await);
        assert_eq!(store.get_task("old").await.unwrap().unwrap().description, "");
        let result = handle_tasks_update(&serde_json::json!({
            "task_id": "old", "description": "仍可編輯"
        }), home.path(), actor).await;
        assert_ne!(result["isError"], true, "{result}");
        let saved = store.get_task("old").await.unwrap().unwrap();
        assert_eq!(saved.assigned_to, "deleted");
        assert_eq!(saved.description, "仍可編輯");
    }
}

#[cfg(test)]
mod model_tier_storage_tests {
    use super::*;

    #[tokio::test]
    async fn tasks_create_without_users_db_is_allowed_and_does_not_create_it() {
        let home = tempfile::tempdir().unwrap();
        super::super::tests::create_test_agent(&home.path().join("agents"), "worker", "");
        let reply = handle_tasks_create(&serde_json::json!({
            "title":"work", "assigned_to":"worker", "kind":"task"
        }), home.path(), RecordActor::Operator("worker")).await;
        assert_ne!(reply["isError"], true, "{reply}");
        let result: Value = serde_json::from_str(reply["content"][0]["text"].as_str().unwrap()).unwrap();
        let id = result["task"]["id"].as_str().unwrap();
        let store = duduclaw_gateway::task_store::TaskStore::open(home.path()).unwrap();
        assert_eq!(store.get_task(id).await.unwrap().unwrap().assigned_to, "worker");
        assert!(!home.path().join("users.db").exists());
    }

    #[tokio::test]
    async fn tasks_create_with_corrupt_users_db_is_refused() {
        let home = tempfile::tempdir().unwrap();
        super::super::tests::create_test_agent(&home.path().join("agents"), "worker", "");
        std::fs::write(home.path().join("users.db"), "not a database").unwrap();
        let reply = handle_tasks_create(&serde_json::json!({
            "title":"work", "assigned_to":"worker", "kind":"task"
        }), home.path(), RecordActor::Operator("worker")).await;
        assert_eq!(reply["isError"], true, "{reply}");
        let text = reply["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("model_tier_caps_unreadable") || text.contains("model_tier_authority_recovery_required"), "{text}");
        assert!(!home.path().join("tasks.db").exists());
        assert_eq!(std::fs::read_to_string(home.path().join("users.db")).unwrap(), "not a database");
    }
}

#[cfg(test)]
mod entry_gate_tests {
    use super::*;

    #[tokio::test]
    async fn mcp_reassignment_entry_gate_matrix() {
        for malformed in [false, true] {
            let home = tempfile::tempdir().unwrap();
            std::fs::write(home.path().join("config.toml"), "[delegation]\npolicy='open'\n").unwrap();
            for id in ["healthy", "worker"] {
                super::super::tests::create_test_agent(&home.path().join("agents"), id, "");
            }
            let path = home.path().join("agents/worker/agent.toml");
            let healthy = std::fs::read_to_string(&path).unwrap();
            std::fs::write(&path, if malformed { "[model".to_string() }
                else { healthy.replace("claude-sonnet-4-6", "gpt-5.4") }).unwrap();
            let store = duduclaw_gateway::task_store::TaskStore::open(home.path()).unwrap();
            for (id, owner) in [("to", "healthy"), ("away", "worker"), ("unassign", "worker"), ("same", "worker"), ("claim", "")] {
                store.insert_task(&duduclaw_gateway::task_store::TaskRow::new(
                    id.into(), "work".into(), String::new(), "medium".into(), owner.into(), "system".into(),
                )).await.unwrap();
            }
            let before = task_row_to_json(&store.get_task("to").await.unwrap().unwrap());
            let refused = handle_tasks_update(&serde_json::json!({
                "task_id":"to", "assigned_to":"worker", "description":"must not write"
            }), home.path(), RecordActor::Operator("worker")).await;
            assert_eq!(refused["isError"], true, "{refused}");
            let text = refused["content"][0]["text"].as_str().unwrap();
            assert!(text.starts_with("Task reassignment refused: "), "{text}");
            assert!(text.contains(if malformed { "agent_config_unreadable" } else { "model_provider_mismatch" }), "{text}");
            assert_eq!(task_row_to_json(&store.get_task("to").await.unwrap().unwrap()), before);
            let refused = handle_tasks_claim(&serde_json::json!({"task_id":"claim"}), home.path(), RecordActor::Agent("worker")).await;
            assert_eq!(refused["isError"], true, "{refused}");
            assert!(store.get_task("claim").await.unwrap().unwrap().assigned_to.is_empty());
            // HEAD rejects an empty assignee at is_valid_agent_id, before delegation.
            let before = task_row_to_json(&store.get_task("unassign").await.unwrap().unwrap());
            let refused = handle_tasks_update(&serde_json::json!({
                "task_id":"unassign", "assigned_to":"", "description":"must not write"
            }), home.path(), RecordActor::Operator("healthy")).await;
            assert_eq!(refused, tool_error(
                "assigned_to must be a valid agent id (lowercase alphanumeric + hyphens), got: "
            ));
            assert_eq!(task_row_to_json(&store.get_task("unassign").await.unwrap().unwrap()), before);
            for (id, dest) in [("away", "healthy"), ("same", "worker")] {
                let before = task_row_to_json(&store.get_task(id).await.unwrap().unwrap());
                let result = handle_tasks_update(&serde_json::json!({
                    "task_id":id, "assigned_to":dest, "description":"edited"
                }), home.path(), RecordActor::Operator("healthy")).await;
                if id == "same" && malformed {
                    assert_eq!(result["isError"], true, "{result}");
                    assert!(result["content"][0]["text"].as_str().unwrap().contains("agent_config_unreadable"));
                    assert_eq!(task_row_to_json(&store.get_task(id).await.unwrap().unwrap()), before);
                    continue;
                }
                assert_ne!(result["isError"], true, "{result}");
                let saved = store.get_task(id).await.unwrap().unwrap();
                assert_eq!(saved.assigned_to, dest);
                assert_eq!(saved.description, "edited");
            }
            std::fs::write(path, healthy).unwrap();
            let result = handle_tasks_update(&serde_json::json!({
                "task_id":"same", "assigned_to":"worker", "description":"healthy edit"
            }), home.path(), RecordActor::Operator("worker")).await;
            assert_ne!(result["isError"], true, "{result}");
            let saved = store.get_task("same").await.unwrap().unwrap();
            assert_eq!(saved.assigned_to, "worker");
            assert_eq!(saved.description, "healthy edit");
            let result = handle_tasks_update(&serde_json::json!({"task_id":"to", "assigned_to":"worker"}),
                home.path(), RecordActor::Operator("worker")).await;
            assert_ne!(result["isError"], true, "{result}");
            assert_eq!(store.get_task("to").await.unwrap().unwrap().assigned_to, "worker");
        }
    }

    #[tokio::test]
    async fn mcp_non_employee_claim_needs_no_employee_directory() {
        let home = tempfile::tempdir().unwrap();
        let store = duduclaw_gateway::task_store::TaskStore::open(home.path()).unwrap();
        let actor = RecordActor::Operator("external-key");
        assert!(actor.agent().is_none());
        assert!(!home.path().join("agents/external-key").exists());
        for status in ["todo", "pending"] {
            let mut row = duduclaw_gateway::task_store::TaskRow::new(
                status.into(), "work".into(), String::new(), "medium".into(),
                String::new(), "system".into(),
            );
            row.status = status.into();
            store.insert_task(&row).await.unwrap();
            let result = handle_tasks_claim(&serde_json::json!({"task_id":status}), home.path(), actor).await;
            assert_ne!(result["isError"], true, "{result}");
            let saved = store.get_task(status).await.unwrap().unwrap();
            assert_eq!(saved.assigned_to, "external-key");
            assert_eq!(saved.status, "in_progress");
            if status == "pending" {
                assert_eq!(saved.claimed_by.as_deref(), Some("external-key"));
            }
        }
        assert!(!home.path().join("agents/external-key").exists());
    }

    #[tokio::test]
    async fn goals_board_tasks_and_schedules_refuse_broken_target_settings() {
        for broken in ["[model", "[agent]\nname='worker'\nstatus='active'\n[model]\npreferred='gpt-5.4'\n[runtime]\nprovider='grok'\n"] {
            let home = tempfile::tempdir().unwrap();
            super::super::tests::create_test_agent(&home.path().join("agents"), "worker", "");
            std::fs::write(home.path().join("agents/worker/agent.toml"), broken).unwrap();
            for args in [
                serde_json::json!({"title":"work", "assigned_to":"worker", "kind":"goal", "plan_first":true}),
                serde_json::json!({"title":"work", "assigned_to":"worker", "kind":"task"}),
                serde_json::json!({"title":"work", "assigned_to":"worker", "kind":"task", "schedule":"0 9 * * 1"}),
                serde_json::json!({"title":"work", "assigned_to":"worker", "kind":"task", "schedule":"2099-01-01T09:00:00Z"}),
            ] {
                let reply = handle_tasks_create(&args, home.path(), RecordActor::Operator("worker")).await;
                assert_eq!(reply["isError"], true, "{reply}");
                let text = reply["content"][0]["text"].as_str().unwrap();
                assert!(text.starts_with("Task creation refused: the target employee's settings are broken or unavailable. An administrator must fix them before this employee can accept work.\n"), "{text}");
                assert!(text.contains("agent_config_unreadable") || text.contains("model_provider_mismatch"), "{text}");
                assert!(!text.contains("agent.toml"), "{text}");
                assert!(!home.path().join("tasks.db").exists());
            }
        }
    }
}

#[cfg(test)]
mod implicit_entry_regression_tests {
    use super::*;

    #[tokio::test]
    async fn existing_implicit_operator_employee_is_gated() {
        let home = tempfile::tempdir().unwrap();
        super::super::tests::create_test_agent(&home.path().join("agents"), "worker", "");
        let path = home.path().join("agents/worker/agent.toml");
        let healthy = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, healthy.replace("claude-sonnet-4-6", "gpt-5.4")).unwrap();
        let reply = handle_tasks_create(&serde_json::json!({"title":"work"}), home.path(), RecordActor::Operator("worker")).await;
        assert_eq!(reply["isError"], true);
        assert!(reply["content"][0]["text"].as_str().unwrap().contains("model_provider_mismatch"));
        assert!(!home.path().join("tasks.db").exists());
    }
}

#[cfg(test)]
mod main_assignment_tests {
    use super::*;
    use std::sync::Arc;
    use duduclaw_isolation::{bounded::{List, Text}, capability::{CapabilityId, CapabilityRecord,
        EmployeeBinding, Lane, Principal, ResourceGrant}, ids::{EmployeeId, RunId, Sha256Digest}};
    use duduclaw_mcp_boundary::{RequestContext, resources::ResourceRoots};
    use crate::mcp_isolation::{IsolatedCall, ISOLATED_CALL};

    fn call(home: &Path, user: &str, agent: &str) -> Arc<IsolatedCall> {
        Arc::new(IsolatedCall { forks: None,
            home: home.to_path_buf(), agent: agent.into(), roots: Arc::new(ResourceRoots::default()),
            parser: None, services: None, execution: None, worker: None, record_resolver: None,
            context: RequestContext::from_verified_record(CapabilityRecord {
                id: CapabilityId(Sha256Digest([1; 32])), employee: EmployeeId([2; 16]), run: RunId([3; 16]),
                task: None,
                principal: Principal::Human { user_id: Text::new(user.into()).unwrap(), generation: 1 },
                employee_binding: EmployeeBinding::Personal(Text::new(user.into()).unwrap()), lane: Lane::Explore,
                tools: List::new(vec![]).unwrap(), resources: List::new(vec![]).unwrap(), policy_revision: 1,
                gateway_epoch: [4; 16], issued_at: 1, not_before: 1, expires_at: 2, nonce: [5; 32], jti: [6; 16],
            }),
        })
    }

    struct TestLiveAuthority;
    impl duduclaw_isolation::capability::LiveRequestVerifier for TestLiveAuthority {
        fn verify_live(&self, _: &CapabilityRecord, _: u64)
            -> std::result::Result<(), duduclaw_mcp_boundary::VerificationError> { Ok(()) }
    }

    async fn task_run_call(home: &Path, user: &str, agent: &str) -> Arc<IsolatedCall> {
        let mut call = call(home, user, agent);
        let current = Arc::get_mut(&mut call).unwrap();
        let mut record = current.context.record().clone();
        let task = Text::new("list-assignment-run".into()).unwrap();
        let store = duduclaw_gateway::task_store::TaskStore::open(home).unwrap();
        store.insert_task(&duduclaw_gateway::task_store::TaskRow::new(
            task.as_str().into(), "Assignment run".into(), String::new(), "medium".into(),
            agent.into(), agent.into(),
        )).await.unwrap();
        // H8 requires a live, owned run task as well as its signed resource grant.
        // Keep the production resolver; only run liveness is supplied by the fixture.
        record.task = Some(task.clone());
        record.tools = List::new(vec![Text::new("create_task".into()).unwrap()]).unwrap();
        record.resources = List::new(vec![ResourceGrant::Employee { id: record.employee },
            ResourceGrant::Task { id: task }]).unwrap();
        record.expires_at = u64::MAX;
        let mut bindings = duduclaw_mcp_boundary::bindings::BindingStore::new(
            rusqlite::Connection::open_in_memory().unwrap()).unwrap();
        bindings.register_principal(&record.principal).unwrap();
        bindings.create_employee(record.employee, &record.employee_binding).unwrap();
        current.record_resolver = Some(Arc::new(
            duduclaw_gateway::isolation_resources::GatewayResourceResolver::new(
                home.to_owned(), record.employee, agent.into(),
                Arc::new(std::sync::Mutex::new(bindings)),
            ).unwrap(),
        ));
        current.context = RequestContext::with_live_verifier(record, Arc::new(TestLiveAuthority));
        call
    }

    fn write_agent(home: &Path, name: &str, role: &str, tools: &str) {
        super::super::tests::create_test_agent(&home.join("agents"), name, "");
        let path = home.join("agents").join(name).join("agent.toml");
        let raw = std::fs::read_to_string(&path).unwrap()
            .replace("role = \"specialist\"", &format!("role = '{role}'"))
            .replace("department = \"\"", "department = 'sales'")
            .replace("allowed_tools = []", &format!("allowed_tools = [{tools}]"));
        // The gateway loads AgentConfig, not the permissive policy-only view.
        toml::from_str::<duduclaw_core::types::AgentConfig>(&raw).unwrap();
        std::fs::write(path, raw).unwrap();
    }

    #[track_caller]
    fn assert_refused(reply: Value, reason: &str) {
        assert_eq!(reply["isError"], true, "{reply}");
        assert!(reply["content"][0]["text"].as_str().unwrap().contains(reason), "{reply}");
    }

    #[tokio::test]
    async fn tasks_create_on_behalf_uses_list_but_cron_and_reminders_remain_admin_only() {
        let home = tempfile::tempdir().unwrap();
        write_agent(home.path(), "worker", "specialist", "'Read'");
        write_agent(home.path(), "main", "main", "'Read'");
        std::fs::write(home.path().join("config.toml"),
            "[general]\ndefault_agent = 'main'\n[delegation]\npolicy = 'department'\nhuman_principal = 'record'\n").unwrap();
        let db = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
        let admin = db.create_user("admin@test.local", "Admin", "TeamPass-12345", duduclaw_auth::UserRole::Admin).unwrap();
        let employee = db.create_user("emp@test.local", "Employee", "TeamPass-12345", duduclaw_auth::UserRole::Employee).unwrap();
        duduclaw_gateway::team_edition::record(home.path(), duduclaw_core::EditionProfile::Enterprise);
        ISOLATED_CALL.scope(call(home.path(), &employee.id, "worker"), async {
            let args = serde_json::json!({"title":"work", "assigned_to":"main"});
            assert_refused(handle_tasks_create(&args, home.path(), RecordActor::Agent("worker")).await,
                "主代理僅管理員可以使用。");
            db.set_main_agent_users(&admin.id, &[employee.id.clone()], true).unwrap();
            assert_refused(handle_tasks_create(&args, home.path(), RecordActor::Agent("worker")).await,
                duduclaw_gateway::on_behalf_of::access::MAIN_TURN_REFUSAL);
            {
                let _list = duduclaw_gateway::on_behalf_of::access::test_list_in_effect_for(home.path());
                let reply = handle_tasks_create(&args, home.path(), RecordActor::Agent("worker")).await;
                assert_ne!(reply["isError"], true, "{reply}");
                let store = duduclaw_gateway::task_store::TaskStore::open(home.path()).unwrap();
                let rows = store.list_tasks(None, None, None).await.unwrap();
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].on_behalf_of, Some(format!("user:{}", employee.id)));
                let update = handle_tasks_update(&serde_json::json!({
                    "task_id":rows[0].id, "assigned_to":"main", "priority":"high"
                }), home.path(), RecordActor::Agent("worker")).await;
                assert_ne!(update["isError"], true, "{update}");
                let plan = serde_json::json!({
                    "goal":"work", "steps":[{"description":"work", "agent":"main"}]
                });
                // List membership alone must not bypass the independent resource gate.
                assert_refused(super::super::bus_tasks::handle_create_task(&plan, home.path(), "worker").await,
                    "無法確認這次操作的資源授權，已拒絕執行。");
                let spec = ISOLATED_CALL.scope(task_run_call(home.path(), &employee.id, "worker").await,
                    super::super::bus_tasks::handle_create_task(&plan, home.path(), "worker")).await;
                assert_ne!(spec["isError"], true, "{spec}");
                // Messaging between employees remains legacy Admin-only, even for listed people.
                assert_eq!(super::super::on_behalf_of::check_human_principal(
                    home.path(), "worker", "main", "send_to_agent", duduclaw_core::DelegationPolicy::Department,
                ).await.unwrap_err(), "主代理僅管理員可以使用。");
                for schedule in ["0 9 * * *", "2099-01-01T09:00:00Z"] {
                    let mut scheduled = args.clone();
                    scheduled["schedule"] = serde_json::json!(schedule);
                    assert_refused(handle_tasks_create(&scheduled, home.path(), RecordActor::Agent("worker")).await,
                        "主代理僅管理員可以使用。");
                }
                assert_refused(handle_schedule_task_for_actor(&serde_json::json!({
                    "cron":"0 9 * * *", "task":"work", "agent_id":"main"
                }), home.path(), RecordActor::Agent("worker")).await, "主代理僅管理員可以使用。");
                ISOLATED_CALL.scope(call(home.path(), &employee.id, "main"), async {
                    assert_refused(handle_create_reminder(&serde_json::json!({
                        "time":"10m", "mode":"agent_callback", "prompt":"work", "agent_id":"main",
                        "channel":"telegram", "chat_id":"123"
                    }), home.path(), RecordActor::Agent("main")).await, "主代理僅管理員可以使用。");
                }).await;
                write_agent(home.path(), "main", "main", "'Read', 'Bash'");
                // Isolation, rather than the shell-tool list, establishes this admission.
                let reply = handle_tasks_create(&args, home.path(), RecordActor::Agent("worker")).await;
                assert_ne!(reply["isError"], true, "{reply}");
                db.set_main_agent_users(&admin.id, &[], true).unwrap();
                assert_refused(handle_tasks_create(&args, home.path(), RecordActor::Agent("worker")).await,
                    "主代理僅管理員可以使用。");
            }
        }).await;
    }

    #[tokio::test]
    async fn manager_ai_schedules_subordinate() {
        let home = tempfile::tempdir().unwrap();
        write_agent(home.path(), "manager-ai", "specialist", "'Read'");
        write_agent(home.path(), "subordinate", "specialist", "'Read'");
        write_agent(home.path(), "outsider", "specialist", "'Read'");
        // Scheduling must be enabled for the acting AI employee; hierarchy
        // authorization remains independently enforced by record authz.
        let manager_path = home.path().join("agents/manager-ai/agent.toml");
        let manager_config = std::fs::read_to_string(&manager_path).unwrap()
            .replace("can_schedule_tasks = false", "can_schedule_tasks = true");
        std::fs::write(manager_path, manager_config).unwrap();
        let subordinate_path = home.path().join("agents/subordinate/agent.toml");
        let subordinate_config = std::fs::read_to_string(&subordinate_path).unwrap()
            .replace("reports_to = \"\"", "reports_to = \"manager-ai\"");
        std::fs::write(subordinate_path, subordinate_config).unwrap();
        std::fs::write(home.path().join("config.toml"),
            "[general]\ndefault_agent = 'main'\n[delegation]\npolicy = 'hierarchy'\nhuman_principal = 'record'\n").unwrap();
        let db = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
        let admin = db.create_user("admin@test.local", "Admin", "TeamPass-12345", duduclaw_auth::UserRole::Admin).unwrap();
        let employee = db.create_user("emp@test.local", "Employee", "TeamPass-12345", duduclaw_auth::UserRole::Employee).unwrap();
        db.set_main_agent_users(&admin.id, &[employee.id.clone()], true).unwrap();
        duduclaw_gateway::team_edition::record(home.path(), duduclaw_core::EditionProfile::Enterprise);

        ISOLATED_CALL.scope(call(home.path(), &employee.id, "manager-ai"), async {
            let args = serde_json::json!({
                "title":"Subordinate daily work", "assigned_to":"subordinate", "schedule":"0 9 * * *"
            });
            let reply = handle_tasks_create(&args, home.path(), RecordActor::Agent("manager-ai")).await;
            assert_ne!(reply["isError"], true, "{reply}");
            let cron = duduclaw_gateway::cron_store::CronStore::open(home.path()).unwrap();
            let rows = cron.list_all().await.unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].agent_id, "subordinate");
            assert_eq!(rows[0].on_behalf_of.as_deref(), Some(format!("user:{}", employee.id).as_str()));

            let unrelated = serde_json::json!({
                "title":"Outsider daily work", "assigned_to":"outsider", "schedule":"0 10 * * *"
            });
            assert_refused(
                handle_tasks_create(&unrelated, home.path(), RecordActor::Agent("manager-ai")).await,
                "outsider",
            );
            assert_eq!(cron.list_all().await.unwrap().len(), 1, "refused schedule must not be persisted");
        }).await;
    }
}
