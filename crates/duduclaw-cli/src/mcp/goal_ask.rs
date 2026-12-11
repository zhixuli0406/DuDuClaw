//! Own-goal questions. The task selector comes exclusively from the verified run.
use super::*;

fn context(home: &Path, agent: &str) -> Option<String> {
    // A process environment task id is not proof of a verified goal round.
    let call = crate::mcp_isolation::current()?;
    if call.home != home || call.agent != agent
        || !duduclaw_mcp_boundary::tool_policy::eligible(&call.context, "goal_ask") { return None; }
    call.context.record().task.as_ref().map(|task| task.as_str().to_owned())
}

/// After asking, this run cannot execute another tool while waiting for a reply.
/// An unreadable run task also closes the gate.
pub(crate) async fn round_paused(home: &Path) -> bool {
    let id = match crate::mcp_isolation::current() {
        Some(call) => {
            if call.home != home { return true; }
            call.context.record().task.as_ref().map(|id| id.as_str().to_owned())
        }
        None => duduclaw_core::host_task_id(),
    };
    let Some(id) = id else { return false; };
    let Ok(store) = duduclaw_gateway::task_store::TaskStore::open(home) else { return true; };
    match store.get_task(&id).await {
        Ok(Some(task)) => task.pending_question_json.is_some()
            || (task.goal_mode && task.status == "needs_human"),
        _ => true,
    }
}

async fn permitted_task(home: &Path, agent: &str) -> Option<String> {
    let task = context(home, agent)?;
    let store = duduclaw_gateway::task_store::TaskStore::open(home).ok()?;
    if !store.goal_ask_allowed(&task, agent).await.ok()? { return None; }
    Some(task)
}

/// The list, dispatcher and handler use the same fail-closed round predicate.
pub(crate) async fn allowed(home: &Path, agent: &str) -> bool {
    super::ask_owner::allowed(home, agent).await || permitted_task(home, agent).await.is_some()
}

pub(crate) async fn handle(args: &Value, home: &Path, actor: RecordActor<'_>) -> Value {
    let Some(agent) = actor.agent() else { return tool_error("goal_ask requires an employee goal round"); };
    super::ask_owner::with_dispatch_barrier(home, agent, "goal_ask", handle_locked(args, home, actor)).await
        .unwrap_or_else(|()| tool_error("無法確認詢問狀態，請立即結束本輪，不得繼續呼叫工具。"))
}

async fn handle_locked(args: &Value, home: &Path, actor: RecordActor<'_>) -> Value {
    let Some(agent) = actor.agent() else { return tool_error("goal_ask requires an employee goal round"); };
    let Some(fields) = args.as_object() else { return tool_error("invalid goal_ask arguments"); };
    if fields.keys().any(|key| !matches!(key.as_str(), "question" | "options" | "ttl_secs")) {
        return tool_error("unknown goal_ask argument");
    }
    let Some(question) = args.get("question").and_then(Value::as_str) else {
        return tool_error("question is required");
    };
    let options = match args.get("options") {
        None => Vec::new(),
        Some(Value::Array(values)) => match values.iter().map(|v| v.as_str().map(str::to_owned)).collect::<Option<Vec<_>>>() {
            Some(values) => values,
            None => return tool_error("options must contain strings"),
        },
        Some(_) => return tool_error("options must be an array"),
    };
    let ttl = match args.get("ttl_secs") {
        None => 86400,
        Some(value) => match value.as_i64() {
            Some(ttl) if ttl > 0 => ttl,
            _ => return tool_error("ttl_secs must be a positive integer"),
        },
    };
    if options.len() >= 2 {
        // The old schema has no default index. Preserve its option order and
        // choose the first option; round up seconds so conversion never shortens
        // the requested wait (the gateway still clamps bounds and deadlines).
        return super::ask_owner::handle(&serde_json::json!({
            "question": question, "options": options, "default_option": 0,
            "wait_mins": (ttl as u64).div_ceil(60),
        }), home, actor).await;
    }
    // Only the deprecated 0/1-option shape uses the old protected-goal rail.
    // The forwarding alias above uses the same host-verified eligibility as
    // ask_owner on every supported runtime/platform.
    let Some(task) = permitted_task(home, agent).await else { return tool_error("goal_ask requires your own active goal round"); };
    let store = match duduclaw_gateway::task_store::TaskStore::open(home) {
        Ok(store) => store,
        Err(_) => return tool_error("task store unavailable"),
    };
    match store.ask_goal_question(&task, agent, question, &options, ttl, chrono::Utc::now()).await {
        Ok(pending) => tool_text(&serde_json::json!({"status":"needs_human", "pause_reason":"awaiting_reply",
            "expires_at":pending.expires_at, "end_round":true,
            "message":"問題已記錄，請立即結束本輪，不要等待或繼續執行；回答會在下一輪以資料帶入。"}).to_string()),
        Err(reason) => tool_error(&reason),
    }
}
