//! Questions and pause checks use the gateway's authenticated live-turn registry.
//! The gateway shares pauses across clients. A durable attempt latch additionally
//! keeps an uncertain ask paused if its response or a later status query is lost.
use std::{collections::HashSet, path::{Path, PathBuf}, sync::{Arc, Mutex, OnceLock}};
use serde_json::Value;
use duduclaw_gateway::owner_ask::route::{AskArguments, Operation, Request, ROUTE,
    MAX_BODY_BYTES, RESPONSE_DOMAIN, RESPONSE_HEADER};
use super::{RecordActor, tool_error, tool_text};

const REFUSED: &str = "這裡無法暫停詢問，請直接在回覆中提問。";
const UNAVAILABLE: &str = "無法確認詢問狀態，請立即結束本輪，不得繼續呼叫工具。";

#[derive(Clone, Hash, PartialEq, Eq)]
struct TurnKey { home: PathBuf, agent: String, turn: String }

tokio::task_local! {
    static DISPATCH_LEASE: (TurnKey, bool, Arc<duduclaw_gateway::owner_ask::dispatch_barrier::DispatchLease>);
}

/// The dispatcher and direct ask handlers share one lease, including the
/// deprecated alias. Never upgrade a shared lease while already executing.
pub(crate) async fn with_dispatch_barrier<F: std::future::Future>(
    home: &Path, agent: &str, tool: &str, future: F,
) -> Result<F::Output, ()> {
    let Some(turn) = turn(home, agent)? else { return Ok(future.await); };
    let key = TurnKey { home: home.into(), agent: agent.into(), turn };
    let exclusive = matches!(tool, "ask_owner" | "goal_ask");
    if let Ok((held, writer, _lease)) = DISPATCH_LEASE.try_with(Clone::clone) {
        if held != key || (exclusive && !writer) { return Err(()); }
        return Ok(future.await);
    }
    let lock_key = key.clone();
    let lease = tokio::task::spawn_blocking(move || {
        duduclaw_gateway::owner_ask::dispatch_barrier::acquire(
            &lock_key.home, &lock_key.agent, &lock_key.turn, exclusive)
    }).await;
    let lease = match lease {
        Ok(Ok(lease)) => lease,
        _ => {
            // acquire publishes the durable pause before admission. Keep
            // this client closed even if the worker panicked or storage failed.
            if exclusive { attempts().lock().unwrap_or_else(|e| e.into_inner()).insert(key.clone()); }
            return Err(());
        }
    };
    DISPATCH_LEASE.scope((key, exclusive, Arc::new(lease)), async { Ok(future.await) }).await
}

fn attempts() -> &'static Mutex<HashSet<TurnKey>> {
    static ATTEMPTS: OnceLock<Mutex<HashSet<TurnKey>>> = OnceLock::new();
    ATTEMPTS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn turn_key(home: &Path, agent: &str) -> Option<TurnKey> {
    Some(TurnKey { home: home.into(), agent: agent.into(), turn: turn(home, agent).ok()?? })
}

fn attempted(key: &TurnKey) -> bool {
    // Poison does not turn a per-turn flow-control latch into a global denial.
    if attempts().lock().unwrap_or_else(|error| error.into_inner()).contains(key) { return true; }
    // Only the unique reservation owner can submit through its own early
    // sticky fence. Everyone else (including another ask) sees the pause.
    if let Ok(Some(paused)) = DISPATCH_LEASE.try_with(|(held, writer, lease)| {
        (held == key && *writer).then(|| lease.attempted().unwrap_or(true))
    }) { return paused; }
    duduclaw_gateway::owner_ask::dispatch_barrier::attempted(&key.home, &key.agent, &key.turn)
        .unwrap_or(true)
}

/// Only the conversation identity belongs to turn_context. The execution-only
/// egress alias must never substitute for it (including schedule/goal turns).
fn turn(home: &Path, agent: &str) -> Result<Option<String>, ()> {
    if let Some(call) = crate::mcp_isolation::current() {
        if call.home != home || call.agent != agent { return Err(()); }
        return duduclaw_gateway::isolation_egress::resolved_identity()
            .map(|(turn, _)| checked_turn(turn)).transpose();
    }
    match crate::mcp_isolation_identity::var(duduclaw_core::ENV_TRUST_TURN_ID) {
        Ok(turn) => checked_turn(turn).map(Some),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(_) => Err(()),
    }
}

fn checked_turn(turn: String) -> Result<String, ()> {
    if duduclaw_gateway::computer_use_sessions::turns::valid_turn_id(&turn) { Ok(turn) }
    else { Err(()) }
}

pub(crate) async fn allowed(home: &Path, agent: &str) -> bool {
    let Some(key) = turn_key(home, agent) else { return false; };
    if attempted(&key) { return false; }
    query(home, agent, Operation::Eligible, None).await
        .is_ok_and(|value| value["ok"] == true && value["eligible"] == true && value["paused"] == false)
}

/// Flow control applies only to an ask in this exact turn. Missing/unknown turn
/// state cannot disable unrelated tools; ask admission itself remains closed.
pub(crate) async fn round_paused(home: &Path, agent: &str) -> bool {
    let Some(key) = turn_key(home, agent) else { return false; };
    if attempted(&key) { return true; }
    let paused = query(home, agent, Operation::Paused, None).await
        .is_ok_and(|value| value["ok"] == true && value["paused"] == true);
    if paused {
        attempts().lock().unwrap_or_else(|error| error.into_inner()).insert(key);
    }
    paused
}

fn arguments(value: &Value) -> Result<AskArguments, &'static str> {
    // deny_unknown_fields also refuses approval_id and caller-supplied identity.
    let args: AskArguments = serde_json::from_value(value.clone()).map_err(|_| "invalid ask_owner arguments")?;
    let valid_text = |text: &str, max: usize| !text.trim().is_empty()
        && text.chars().count() <= max && !text.contains('\0');
    if !valid_text(&args.question, 1000) { return Err("question must contain 1–1000 characters"); }
    if !(2..=4).contains(&args.options.len()) || args.options.iter().any(|text| !valid_text(text, 60)) {
        return Err("options must contain 2–4 strings of 1–60 characters");
    }
    if args.default_option >= args.options.len() { return Err("default_option must index an option"); }
    Ok(args)
}

pub(crate) async fn handle(value: &Value, home: &Path, actor: RecordActor<'_>) -> Value {
    let Some(agent) = actor.agent() else { return tool_error(REFUSED); };
    with_dispatch_barrier(home, agent, "ask_owner", handle_locked(value, home, actor)).await
        .unwrap_or_else(|()| tool_error(UNAVAILABLE))
}

async fn handle_locked(value: &Value, home: &Path, actor: RecordActor<'_>) -> Value {
    let args = match arguments(value) { Ok(args) => args, Err(reason) => return tool_error(reason) };
    let Some(agent) = actor.agent() else { return tool_error(REFUSED); };
    if !allowed(home, agent).await { return tool_error(REFUSED); }
    let Some(key) = turn_key(home, agent) else { return tool_error(REFUSED); };
    // Reserve before the first await that may submit the ask. Cancellation or
    // a lost response must not let this turn continue or retry the question.
    if !attempts().lock().unwrap_or_else(|error| error.into_inner()).insert(key.clone()) {
        return tool_error(UNAVAILABLE);
    }
    if !duduclaw_gateway::owner_ask::dispatch_barrier::mark_attempt(home, agent, &key.turn)
        .unwrap_or(false) { return tool_error(UNAVAILABLE); }
    match query_turn(home, agent, key.turn, Operation::Ask, Some(args)).await {
        Ok(mut response) if response["ok"] == true && response["paused"] == true
            && response["end_round"] == true && response["id"].as_str().is_some_and(|id| !id.is_empty()) => {
            response["message"] = Value::String("問題已記錄，請立即結束本輪，不要等待或繼續執行；回答會在下一輪以資料帶入，不代表任何審批授權。".into());
            tool_text(&response.to_string())
        }
        // The gateway may have persisted the question before a lost response.
        // Never fall back to local writes or retry an uncertain ask.
        _ => tool_error(UNAVAILABLE),
    }
}

async fn query(home: &Path, agent: &str, op: Operation, arguments: Option<AskArguments>) -> Result<Value, ()> {
    let turn_id = turn(home, agent)?.ok_or(())?;
    query_turn(home, agent, turn_id, op, arguments).await
}

async fn query_turn(home: &Path, agent: &str, turn_id: String, op: Operation, arguments: Option<AskArguments>) -> Result<Value, ()> {
    let env = |name| crate::mcp_isolation_identity::var(name).map_err(|_| ());
    if env(duduclaw_core::ENV_AGENT_ID)? != agent { return Err(()); }
    let key = env(duduclaw_core::ENV_MCP_API_KEY)?;
    let token = env(duduclaw_core::ENV_AGENT_TOKEN)?;
    post(home, agent, &key, &token, &Request { op, turn_id, arguments }).await
}

async fn post(home: &Path, agent: &str, key: &str, token: &str, request: &Request) -> Result<Value, ()> {
    if key.is_empty() || token.is_empty() || !duduclaw_core::is_valid_agent_id(agent) { return Err(()); }
    let bytes = serde_json::to_vec(request).map_err(|_| ())?;
    if bytes.len() > MAX_BODY_BYTES { return Err(()); }
    let timestamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| ())?.as_secs();
    let nonce: [u8; 16] = rand::random();
    let (port, _) = duduclaw_core::gateway_port_for_home(home);
    let client = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(5)).build().map_err(|_| ())?;
    let mut post = client.post(format!("http://127.0.0.1:{port}{ROUTE}"))
        .header("Content-Type", "application/json");
    for (name, value) in super::computer_use_client::signed_headers(key, agent, token, timestamp, &nonce, &bytes) {
        post = post.header(name, value);
    }
    let mut response = post.body(bytes).send().await.map_err(|_| ())?;
    if !response.status().is_success() { return Err(()); }
    let signature = response.headers().get(RESPONSE_HEADER).and_then(|v| v.to_str().ok())
        .ok_or(())?.to_owned();
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| ())? {
        if bytes.len() + chunk.len() > MAX_BODY_BYTES { return Err(()); }
        bytes.extend_from_slice(&chunk);
    }
    interpret(key, agent, token, &hex::encode(nonce), &bytes, &signature)
}

fn interpret(key: &str, agent: &str, token: &str, nonce: &str, bytes: &[u8], signature: &str) -> Result<Value, ()> {
    if !duduclaw_core::verify_internal_request_signature(key.as_bytes(), agent, token,
        RESPONSE_DOMAIN, nonce, bytes, signature) { return Err(()); }
    serde_json::from_slice(bytes).map_err(|_| ())
}

#[cfg(test)]
pub(crate) mod tests;
