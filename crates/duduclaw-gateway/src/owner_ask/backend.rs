//! Bridge the authenticated live-turn route to durable question storage.
use std::{future::Future, path::{Path, PathBuf}, pin::Pin};
use chrono::{DateTime, Utc};
use rusqlite::{params, OptionalExtension};
use super::{config::Config, route::{self, AskArguments, Backend, Kind, ResolvedTurn}, store::Store};
use crate::fs_safe::sqlite::{self, Access};

pub(super) struct DurableBackend { home: PathBuf, store: Store }

impl DurableBackend {
    pub fn new(home: PathBuf, store: Store) -> Self { Self { home, store } }
}

impl Backend for DurableBackend {
    fn available(&self, context: &ResolvedTurn) -> bool {
        admitted(&self.home, context, Utc::now()).is_ok() && self.store.available()
    }

    fn ask<'a>(&'a self, context: ResolvedTurn, arguments: AskArguments)
        -> Pin<Box<dyn Future<Output = Result<String, ()>> + Send + 'a>> {
        let home = self.home.clone();
        let store = self.store.clone();
        Box::pin(async move {
            let ask = tokio::task::spawn_blocking(move || {
                let now = Utc::now();
                let deadline = admitted(&home, &context, now).map_err(|_| ())?;
                let mut context = context;
                if context.kind == Kind::Goal && context.owner_user_id.is_none() {
                    let conn = sqlite::open_existing(&home, "tasks.db", Access::ReadOnly).map_err(|_| ())?;
                    let task = conn.query_row(&format!("SELECT {} FROM tasks WHERE id=?1", crate::task_store::TASK_COLUMNS),
                        [&context.ref_id], crate::task_store::row_to_task).map_err(|_| ())?;
                    context.owner_user_id = Some(super::surface::goal_owner(&home, &task).map_err(|_| ())?);
                }
                let ask = if context.kind == Kind::Chat {
                    let generation = super::chat::source_generation(&home, &context).map_err(|_| ())?;
                    store.create_chat(&context, &arguments, &generation, now)
                } else { store.create(&context, &arguments, deadline, now) };
                let ask = ask.map_err(|_| ())?;
                if context.kind == Kind::Chat && super::surface::bind_chat(&home, &ask).is_err() {
                    let _ = store.cancel(&ask.id, now);
                    return Err(());
                }
                if context.kind == Kind::Schedule {
                    if super::schedule::bind(&home, &ask).is_err() {
                        let _ = store.cancel(&ask.id, now);
                        return Err(());
                    }
                }
                Ok(ask)
            }).await.map_err(|_| ())??;
            if ask.kind == "goal" {
                let result = match crate::task_store::TaskStore::open(&self.home) {
                    Ok(tasks) => tasks.bind_owner_ask(&ask).await,
                    Err(error) => Err(error),
                };
                if result.is_err() {
                    let _ = self.store.cancel(&ask.id, Utc::now());
                    return Err(());
                }
            }
            Ok(ask.id)
        })
    }
}

/// Eligibility and dispatch both re-read mutable source/config gates. Destination
/// admission and answer authorization remain with the later delivery handlers.
fn admitted(home: &Path, context: &ResolvedTurn, now: DateTime<Utc>) -> Result<Option<DateTime<Utc>>, String> {
    let snapshot = crate::turn_context::owner_ask_turn(&context.agent_id, &context.turn_id)
        .ok_or("owner ask turn ended")?;
    if route::resolve(&context.agent_id, &context.turn_id, &snapshot).as_ref() != Some(context) {
        return Err("owner ask turn changed".into());
    }
    let raw = std::fs::read_to_string(home.join("agents").join(&context.agent_id).join("agent.toml"))
        .map_err(|_| "owner ask employee unavailable")?;
    if toml::from_str::<toml::Value>(&raw).is_err() || !Config::load(home, &context.agent_id).enabled {
        return Err("owner asks disabled".into());
    }
    match context.kind {
        Kind::Chat => {
            super::chat::source_generation(home, context)?;
            let session = context.session_id.as_deref().ok_or("chat session missing")?;
            if !Store::existing(home)?.chat_questions(session)?.is_empty() {
                return Err("chat already awaits an owner answer".into());
            }
            Ok(None)
        }
        Kind::Goal => {
            let conn = sqlite::open_existing(home, "tasks.db", Access::ReadOnly)?;
            let task = conn.query_row(&format!("SELECT {} FROM tasks WHERE id=?1", crate::task_store::TASK_COLUMNS),
                [&context.ref_id], crate::task_store::row_to_task).optional().map_err(|e| e.to_string())?
                .ok_or("owner ask task missing")?;
            let stopped: bool = conn.query_row(&format!("SELECT {}", crate::task_store::in_stop_tree_sql("?1")),
                [&task.id], |r| r.get(0)).map_err(|e| e.to_string())?;
            if !task.goal_mode || !matches!(task.kind, crate::task_store::TaskKind::Task | crate::task_store::TaskKind::Goal)
                || task.status != "in_progress" || task.assigned_to != context.agent_id
                || task.claimed_by.as_deref().is_some_and(|agent| agent != context.agent_id)
                || task.pending_question_json.is_some() || stopped
                || task.on_behalf_of.as_deref().and_then(|s| s.strip_prefix("user:")) != context.owner_user_id.as_deref() {
                return Err("owner ask task no longer eligible".into());
            }
            if context.owner_user_id.is_none() { super::surface::goal_owner(home, &task)?; }
            let deadline = task.deadline_at.as_deref().map(|s| DateTime::parse_from_rfc3339(s)
                .map(|d| d.with_timezone(&Utc))).transpose().map_err(|_| "invalid task deadline")?;
            if deadline.is_some_and(|d| d <= now) { return Err("task deadline passed".into()); }
            Ok(deadline)
        }
        Kind::Schedule => {
            let source = context.execution_source.as_ref().ok_or("schedule source missing")?;
            if source.id != context.ref_id || Some(source.owner_user_id.as_str()) != context.owner_user_id.as_deref() {
                return Err("schedule source mismatch".into());
            }
            let allowed: bool = match source.kind.as_str() {
                "cron" => {
                    let conn = sqlite::open_existing(home, "cron_tasks.db", Access::ReadOnly)?;
                    conn.query_row("SELECT EXISTS(SELECT 1 FROM cron_tasks WHERE id=?1 AND agent_id=?2
                        AND enabled=1 AND on_behalf_of=?3 AND COALESCE(scoped_by_user_id,created_by_user_id)=?4)",
                        params![source.id, context.agent_id, format!("user:{}", source.owner_user_id), source.owner_user_id],
                        |r| r.get(0)).map_err(|e| e.to_string())?
                }
                "assign_schedule" => {
                    let conn = sqlite::open_existing(home, "tasks.db", Access::ReadOnly)?;
                    conn.query_row("SELECT EXISTS(SELECT 1 FROM assign_schedules WHERE id=?1 AND agent_id=?2
                        AND creator_user_id=?3 AND status IN ('active','done'))",
                        params![source.id, context.agent_id, source.owner_user_id], |r| r.get(0)).map_err(|e| e.to_string())?
                }
                _ => false,
            };
            if !allowed || !super::schedule::accepts(home, context)? {
                return Err("owner ask schedule no longer eligible".into());
            }
            Ok(None)
        }
    }
}
