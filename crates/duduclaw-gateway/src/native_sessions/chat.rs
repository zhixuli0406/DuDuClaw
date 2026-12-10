//! Chat entry integration shared by channels and authenticated webchat.
use std::cell::RefCell;
use std::path::Path;
use std::sync::{Arc, Mutex};

use duduclaw_core::types::{CapabilitiesConfig, RuntimeSection, RuntimeType, SandboxLevel};
use rusqlite::OptionalExtension;
use serde::Deserialize;

use super::{MismatchReason as R, NativeTurnRef, ResumeDecision};
use super::eligibility::{digest, eligibility};
use super::store::{NativeSessionStore, NativeThreadRow};
use crate::runtime::{RuntimeContext, prompt_budget::PromptLayout};
use crate::session_notice::PreparedPrompt;

#[derive(Default, Deserialize)]
#[serde(default)]
struct Config { runtime: RuntimeSection, capabilities: CapabilitiesConfig }

pub(crate) fn effective_config(home: &Path, dir: &Path) -> Result<(bool, bool, Vec<u8>), R> {
    let agent = duduclaw_core::agent_toml::read_effective_text(dir).map_err(|_| R::Disabled)?;
    let config: Config = toml::from_str(&agent).map_err(|_| R::Disabled)?;
    let global = std::fs::read_to_string(home.join("config.toml")).map_err(|_| R::Disabled)?;
    let enabled = config.runtime.native_resume && super::config::NativeSessionsConfig::from_text(Some(&global)).enabled;
    let sandboxed = config.capabilities.sandbox_level() != SandboxLevel::FullAccess;
    let bytes = serde_json::to_vec(&(agent, global)).map_err(|_| R::PermissionsChanged)?;
    Ok((enabled, sandboxed, digest(bytes)))
}

pub(crate) struct ChatTurn<'a> {
    pub home: &'a Path,
    pub agent_dir: &'a Path,
    pub agent_id: &'a str,
    pub session: &'a str,
    pub generation: Option<&'a str>,
    pub user_message_id: Option<i64>,
    pub runtime: RuntimeType,
    pub model: &'a str,
    pub system: &'a str,
    pub current: &'a PreparedPrompt,
    pub layout: Option<&'a PromptLayout>,
    pub compressed: bool,
}

pub(crate) async fn prepare(input: ChatTurn<'_>, sessions: &crate::session::SessionManager,
    thread: &crate::channel_reply::history::ThreadMerge) -> NativeTurnRef {
    let (enabled, sandboxed, config_digest) = effective_config(input.home, input.agent_dir)
        .unwrap_or((false, false, Vec::new()));
    let sections = input.layout.and_then(|layout| layout.native_sections(input.system));
    let base_digest = sections.as_ref().map(|(base, _)| digest(base)).unwrap_or_default();
    let (base, volatile) = sections.unwrap_or_default();
    let mut turn = NativeTurnRef {
        home: input.home.into(), agent_dir: input.agent_dir.into(), agent_id: input.agent_id.into(),
        session_id: input.session.into(), generation: input.generation.unwrap_or_default().into(),
        cleanup_revision: super::sweep::revision(input.home).unwrap_or(-1),
        session_key: String::new(), runtime: input.runtime, gateway_epoch: vec![], enabled,
        protected: duduclaw_core::execution_gate::isolation_required(), explore: crate::explore_lane::in_explore(),
        team_role: crate::runtime::ROLE_COST_ATTRIBUTION.try_with(|_| ()).is_ok(), sandboxed,
        seal_valid: false, load_failure: None, failover: false, history_valid: false,
        retry_after_failure: false, notice_inserted: false, foreign_turns: thread.unavailable,
        compressed: input.compressed, user_message_id: input.user_message_id.unwrap_or_default(),
        previous_assistant_id: 0, previous_assistant_digest: vec![], summarized_through_turn: 0,
        base_digest, exec_digest: vec![], model: input.model.into(), effort: String::new(), cli_version: String::new(),
        config_digest, base, volatile, full_system: input.system.into(), current: input.current.clone(),
        outcome: Arc::new(Mutex::new(ResumeDecision::Restarted { reason: R::Unguarded })),
        attempted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        finalized: false,
    };
    let row = if enabled && matches!(input.runtime, RuntimeType::Codex | RuntimeType::Grok) {
        match NativeSessionStore::open(input.home) {
            Ok(store) => {
                turn.gateway_epoch = store.gateway_epoch().to_vec();
                turn.session_key = store.session_key(input.session, &turn.generation).unwrap_or_default();
                match store.load_for_resume(input.runtime.as_str(), input.agent_id, input.session, &turn.generation) {
                    Ok(mut opened) => {
                        if let Some(opened) = opened.as_mut() {
                            if let Some(id) = pending_assistant(&turn, sessions, &opened.row).await {
                                if store.bind_assistant(opened, id).is_err() { turn.load_failure = Some(R::SealInvalid); }
                            }
                        }
                        turn.seal_valid = opened.is_some(); opened.map(|v| v.row)
                    }
                    Err(reason) => { turn.load_failure = Some(reason); None }
                }
            }
            Err(_) => { turn.load_failure = Some(R::SealInvalid); None }
        }
    } else { None };
    if let Some(row) = &row {
        turn.foreign_turns |= thread.foreign_since(row.last_assistant_message_id);
    }
    if history(&mut turn, sessions, row.as_ref()).await.is_err() { turn.history_valid = false; }
    turn.set_decision(eligibility(&turn, row.as_ref()));
    turn
}

/// A runtime result is not a delivered chat row. Bind its authenticated digest
/// only to an exact, visible pair followed by this turn's sole new user row.
/// Edited/guarded answers, failed delivery, notices and cancelled runs restart.
pub(crate) async fn pending_assistant(turn: &NativeTurnRef,
    sessions: &crate::session::SessionManager, row: &NativeThreadRow) -> Option<i64> {
    if row.last_assistant_message_id != 0 || row.last_assistant_digest.len() != 32 { return None; }
    let conn = sessions.acquire().await;
    let (generation, summarized): (String, i64) = conn.query_row(
        "SELECT created_at,summarized_through_turn FROM sessions WHERE id=?1", [&turn.session_id],
        |r| Ok((r.get(0)?, r.get(1)?))).ok()?;
    if generation != turn.generation || summarized != row.summarized_through_turn { return None; }
    let mut stmt = conn.prepare("SELECT id,role,content,hidden,undone_at,notice_kind,delivery_pending
        FROM session_messages WHERE session_id=?1 AND id>=?2 ORDER BY id LIMIT 4").ok()?;
    let rows = stmt.query_map(rusqlite::params![turn.session_id, row.last_user_message_id], |r| Ok((
        r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, bool>(3)?,
        r.get::<_, Option<String>>(4)?, r.get::<_, Option<String>>(5)?, r.get::<_, bool>(6)?,
    ))).ok()?.collect::<Result<Vec<_>, _>>().ok()?;
    if rows.len() != 3 || rows[0].0 != row.last_user_message_id || rows[0].1 != "user"
        || rows[1].1 != "assistant" || rows[2].0 != turn.user_message_id || rows[2].1 != "user"
        || rows.iter().any(|r| r.3 || r.4.is_some() || r.5.is_some() || r.6)
        || digest(&rows[1].2) != row.last_assistant_digest { return None; }
    Some(rows[1].0)
}

/// Inspect physical rows as well as visible history. Hidden failure notices,
/// undone replies and queued extra user messages must not disappear at this gate.
pub(super) async fn history(turn: &mut NativeTurnRef, sessions: &crate::session::SessionManager,
    row: Option<&NativeThreadRow>) -> Result<(), rusqlite::Error> {
    let mut conn = sessions.acquire().await;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)?;
    let (generation, summarized): (String, i64) = tx.query_row(
        "SELECT created_at,summarized_through_turn FROM sessions WHERE id=?1", [&turn.session_id],
        |r| Ok((r.get(0)?, r.get(1)?)))?;
    turn.summarized_through_turn = summarized;
    let previous: Option<(i64, String)> = tx.query_row(
        "SELECT id,content FROM session_messages WHERE session_id=?1 AND role='assistant'
         AND hidden=0 AND undone_at IS NULL AND (notice_kind IS NULL OR notice_kind='owner_question') ORDER BY id DESC LIMIT 1",
        [&turn.session_id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
    turn.previous_assistant_id = 0;
    turn.previous_assistant_digest.clear();
    if let Some((id, content)) = previous {
        turn.previous_assistant_id = id;
        turn.previous_assistant_digest = digest(content);
    }
    let anchor = row.map(|row| row.last_assistant_message_id).unwrap_or(turn.previous_assistant_id);
    let mut stmt = tx.prepare("SELECT id,role,hidden,undone_at,notice_kind FROM session_messages
        WHERE session_id=?1 AND id>=?2 ORDER BY id")?;
    let rows = stmt.query_map(rusqlite::params![turn.session_id, anchor], |r| Ok((
        r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, bool>(2)?,
        r.get::<_, Option<String>>(3)?, r.get::<_, Option<String>>(4)?,
    )))?.collect::<Result<Vec<_>, _>>()?;
    turn.retry_after_failure = rows.iter().any(|r| r.4.as_deref() == Some("turn_failure"));
    let known_row = |r: &(i64, String, bool, Option<String>, Option<String>)| r.4.is_none()
        || (r.0 == anchor && r.1 == "assistant" && r.4.as_deref() == Some("owner_question"))
        || (r.0 == turn.user_message_id && r.1 == "user" && r.4.as_deref() == Some("owner_answer"));
    turn.notice_inserted = rows.iter().any(|r| r.4.as_deref() != Some("turn_failure") && !known_row(r));
    turn.history_valid = !turn.generation.is_empty() && generation == turn.generation
        && rows.len() == 2 && rows[0].0 == anchor && rows[0].1 == "assistant"
        && rows[1].0 == turn.user_message_id && rows[1].1 == "user"
        && rows.iter().all(|r| !r.2 && r.3.is_none() && known_row(r));
    drop(stmt);
    tx.commit()
}

tokio::task_local! { static CHAT_NATIVE: RefCell<Option<NativeTurnRef>>; }

pub(crate) async fn scope<F: std::future::Future>(turn: Option<NativeTurnRef>, future: F) -> F::Output {
    CHAT_NATIVE.scope(RefCell::new(turn), future).await
}

/// Single-use and exact-call bound. Utility work triggered inside a chat scope
/// cannot consume the chat's authorization or inherit its native session.
pub(crate) fn take(context: &RuntimeContext, prompt: &PreparedPrompt, chat: bool) -> Option<NativeTurnRef> {
    if !chat || crate::runtime_dispatch::in_utility_call()
        || crate::runtime::ROLE_COST_ATTRIBUTION.try_with(|_| ()).is_ok() { return None; }
    CHAT_NATIVE.try_with(|slot| {
        let mut slot = slot.borrow_mut();
        let turn = slot.as_ref()?;
        if context.agent_id != turn.agent_id || context.agent_dir.as_ref() != Some(&turn.agent_dir)
            || context.home_dir != turn.home || context.system_prompt != turn.full_system
            || prompt.as_str() != turn.current.as_str() { return None; }
        let mut turn = slot.take()?;
        turn.retry_after_failure |= turn.attempted.swap(true, std::sync::atomic::Ordering::AcqRel);
        Some(turn)
    }).ok().flatten()
}
