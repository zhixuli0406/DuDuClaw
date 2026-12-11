//! Deadline processing. Outcomes are answer data, never authorization grants.
use std::{path::Path, sync::OnceLock};
use chrono::{DateTime, Utc};
use rusqlite::params;
use super::{store::{Ask, Store}, state::State};

pub(super) fn migrate(tx: &rusqlite::Transaction<'_>) -> Result<(), String> {
    tx.execute_batch("CREATE TABLE IF NOT EXISTS owner_ask_timeouts (
        ask_id TEXT PRIMARY KEY, notice_sent INTEGER NOT NULL DEFAULT 0, done INTEGER NOT NULL DEFAULT 0);
        CREATE TRIGGER IF NOT EXISTS owner_ask_timeouts_delete AFTER DELETE ON owner_asks
            BEGIN DELETE FROM owner_ask_timeouts WHERE ask_id=OLD.id; END;")
        .map_err(|e| e.to_string())
}

pub(crate) fn notice_sent(home: &Path, id: &str) -> Result<bool, String> {
    Store::existing(home)?.connection()?.query_row("SELECT EXISTS(SELECT 1 FROM owner_ask_timeouts
        WHERE ask_id=?1 AND notice_sent=1)", [id], |r| r.get(0)).map_err(|e| e.to_string())
}

pub(crate) fn mark_notice_sent(home: &Path, id: &str) -> Result<(), String> {
    Store::existing(home)?.connection()?.execute("UPDATE owner_ask_timeouts SET notice_sent=1 WHERE ask_id=?1 AND done=0", [id])
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub(crate) fn continuation_ready(home: &Path, id: &str) -> Result<bool, String> {
    let store = Store::existing(home)?;
    store.restrict_timeout(id)?;
    Ok(store.get(id)?.is_some_and(|a| a.state == State::TimeoutDefault) && notice_sent(home, id)?)
}

/// A stop/clear/delete wins even after the timeout outcome was committed.
async fn live(home: &Path, ask: &Ask) -> Result<bool, String> {
    if crate::turn_context::owner_ask_turn(&ask.agent_id, &ask.turn_id).is_some() { return Ok(false); }
    match ask.kind.as_str() {
        "chat" => {
            let conn = crate::fs_safe::sqlite::open_existing(home, "sessions.db", crate::fs_safe::sqlite::Access::ReadOnly)?;
            let generation = Store::existing(home)?.chat_generation(&ask.id)?.ok_or("missing chat generation")?;
            let exists: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1 AND agent_id=?2
                AND created_at=?3 AND archived_at IS NULL AND user_cleared_at IS NULL AND archive_reason IS NOT 'user')",
                params![ask.session_id, ask.agent_id, generation], |r| r.get(0)).map_err(|e| e.to_string())?;
            if !exists { Store::existing(home)?.cancel_resolved(&ask.id, Utc::now())?; }
            Ok(exists)
        }
        "goal" => {
            if crate::dispatcher::goal_turn_active(home, &ask.ref_id).await? { return Ok(false); }
            let tasks = crate::task_store::TaskStore::open(home)?;
            let task = tasks.get_task(&ask.ref_id).await?;
            let stopped: bool = crate::fs_safe::sqlite::open_existing(home, "tasks.db", crate::fs_safe::sqlite::Access::ReadOnly)?
                .query_row(&format!("SELECT {}", crate::task_store::in_stop_tree_sql("?1")), [&ask.ref_id], |r| r.get(0))
                .map_err(|e| e.to_string())?;
            let bound = !stopped && task.as_ref().is_some_and(|task| ask.owner_user_id.is_some() && task.status == "needs_human"
                && task.assigned_to == ask.agent_id
                && super::surface::goal_owner(home, task).ok().as_deref() == ask.owner_user_id.as_deref()
                && task.pending_question_json.as_deref()
                    .and_then(|s| serde_json::from_str::<crate::task_store::PendingQuestion>(s).ok())
                    .and_then(|q| q.owner_ask_id).as_deref() == Some(ask.id.as_str()));
            if !bound { Store::existing(home)?.cancel_work(&ask.id, Utc::now())?; }
            Ok(bound)
        }
        "schedule" => {
            // The scheduler owns checking deleted/disabled/replaced runs.
            Ok(super::schedule::validate_answer(home, ask).await.is_ok())
        }
        _ => Ok(false),
    }
}

/// Single lock-holder pass. Concurrent goal and maintenance ticks share this
/// mutex; durable outbox rows survive a restart between notice and resume.
pub(crate) async fn tick(home: &Path, now: DateTime<Utc>) -> Result<(), String> {
    if !duduclaw_core::gateway_instance::held(home) { return Ok(()); }
    static TICK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    let _guard = TICK.get_or_init(|| tokio::sync::Mutex::new(())).lock().await;
    if !crate::fs_safe::sqlite::database_path(home, super::store::DATABASE).exists() { return Ok(()); }
    let store = Store::existing(home)?;
    for ask in store.due(now)? {
        if !duduclaw_core::gateway_instance::held(home) { return Ok(()); }
        let result = match live(home, &ask).await {
            Ok(true) => store.timeout(&ask.id, now).map(|_| ()),
            Ok(false) => Ok(()),
            Err(error) => Err(error),
        };
        if let Err(error) = result { tracing::warn!(ask_id = %ask.id, %error, "owner question deadline withheld"); }
    }
    let ids: Vec<String> = {
        let conn = store.connection()?;
        let mut stmt = conn.prepare("SELECT ask_id FROM owner_ask_timeouts WHERE done=0 ORDER BY rowid LIMIT 500").map_err(|e| e.to_string())?;
        let rows = stmt.query_map([], |r| r.get(0)).map_err(|e| e.to_string())?;
        rows.collect::<rusqlite::Result<_>>().map_err(|e| e.to_string())?
    };
    for id in ids {
        if let Err(error) = process(home, &store, &id).await {
            tracing::warn!(ask_id = %id, %error, "owner question timeout remains paused");
        }
    }
    Ok(())
}

async fn process(home: &Path, store: &Store, id: &str) -> Result<(), String> {
    if !duduclaw_core::gateway_instance::held(home) { return Ok(()); }
    store.restrict_timeout(id)?;
    let Some(ask) = store.get(id)? else { return Ok(()); };
    if !matches!(ask.state, State::TimeoutDefault | State::TimeoutPaused) {
        return done(store, id);
    }
    if !live(home, &ask).await? { return Ok(()); }
    if ask.state == State::TimeoutPaused && ask.kind == "goal" {
        crate::task_store::TaskStore::open(home)?.apply_owner_ask_resolution(&ask).await?;
    }
    if !notice_sent(home, id)? {
        let text = super::text::Language::load(home).await.timeout(&ask);
        // Pin to the delivered card when possible; never silently relocate a
        // chat. Background work may try the next currently admitted surface.
        let mut targets = super::surface::delivered(home, id)?.into_iter().collect::<Vec<_>>();
        for target in super::surface::candidates(home, &ask, Utc::now()).await? {
            if !targets.contains(&target) { targets.push(target); }
        }
        let mut sent = false;
        for target in targets {
            if super::channel::send(home, &ask, &target, &text, false).await.is_ok() {
                sent = true;
                break;
            }
        }
        if !sent { return Err("timeout notice not delivered; continuation withheld".into()); }
        mark_notice_sent(home, id)?;
    }
    if !duduclaw_core::gateway_instance::held(home) || !live(home, &ask).await? { return Ok(()); }
    // Re-read after network awaits: an owner answer/cancellation may have won.
    let current = store.get(id)?.ok_or("question removed")?;
    if current.state != ask.state {
        // A concurrent policy narrowing reset the outbox for a pause notice.
        return if current.state == State::TimeoutPaused { Ok(()) } else { done(store, id) };
    }
    match ask.kind.as_str() {
        "goal" => {
            let applied = crate::task_store::TaskStore::open(home)?.apply_owner_ask_resolution(&current).await?;
            if current.state == State::TimeoutDefault && !applied { return Err("goal continuation withheld".into()); }
        }
        "schedule" if ask.state == State::TimeoutDefault => super::schedule::timeout_notice_delivered(home, id)?,
        "chat" if ask.state == State::TimeoutDefault => super::resume::enqueue(home, &current)?,
        _ => {}
    }
    done(store, id)
}

fn done(store: &Store, id: &str) -> Result<(), String> {
    store.connection()?.execute("UPDATE owner_ask_timeouts SET done=1 WHERE ask_id=?1", [id]).map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::owner_ask::{test_support::Fixture, route::Kind};

    #[tokio::test]
    async fn timeout_default_sends_notice_before_resume() {
        let f = Fixture::new(Kind::Chat).await;
        let resolved = f.store.timeout(&f.ask.id, Utc::now()).unwrap().unwrap();
        assert!(super::super::resume::enqueue(f.home.path(), &resolved).is_err());
        assert!(!notice_sent(f.home.path(), &f.ask.id).unwrap());
        let count: i64 = f.store.connection().unwrap().query_row("SELECT count(*) FROM owner_ask_chat_resume", [], |r| r.get(0)).unwrap();
        assert_eq!(count, 0);
        duduclaw_core::gateway_instance::acquire(f.home.path()).unwrap();
        tick(f.home.path(), Utc::now()).await.unwrap();
        assert!(notice_sent(f.home.path(), &f.ask.id).unwrap());
        let rows = f.sessions.get_messages(&f.session).await.unwrap();
        assert!(rows.iter().any(|r| r.content.contains("採用預設選項：Table")));
        let state: String = f.store.connection().unwrap().query_row("SELECT state FROM owner_ask_chat_resume WHERE ask_id=?1", [&f.ask.id], |r| r.get(0)).unwrap();
        assert_eq!(state, "pending");
        let totals = f.store.daily(Utc::now().date_naive() - chrono::Duration::days(1), Utc::now().date_naive()).unwrap();
        assert_eq!(totals.iter().map(|d| d.timeout_default).sum::<i64>(), 1);
        assert_eq!(totals.iter().map(|d| d.answered + d.picked_default).sum::<i64>(), 0);
        tick(f.home.path(), Utc::now()).await.unwrap();
        assert_eq!(f.sessions.get_messages(&f.session).await.unwrap().len(), rows.len());
    }

    #[tokio::test]
    async fn timeout_runs_only_on_lock_holder() {
        let f = Fixture::new(Kind::Chat).await;
        tick(f.home.path(), Utc::now()).await.unwrap();
        assert_eq!(f.store.get(&f.ask.id).unwrap().unwrap().state, State::Waiting);
        assert!(f.sessions.get_messages(&f.session).await.unwrap().is_empty());
        duduclaw_core::gateway_instance::acquire(f.home.path()).unwrap();
        tick(f.home.path(), Utc::now()).await.unwrap();
        assert_eq!(f.store.get(&f.ask.id).unwrap().unwrap().state, State::TimeoutDefault);
    }

    #[tokio::test]
    async fn timeout_never_touches_approval_broker() {
        let f = Fixture::new(Kind::Chat).await;
        let broker = crate::approval::ApprovalBroker::open(f.home.path()).unwrap();
        let approval = broker.request("worker", "mcp_call", "Write requires approval",
            serde_json::json!({"name":"write_file","arguments":{"path":"report.txt","content":"test"}}), 300).await.unwrap();
        duduclaw_core::gateway_instance::acquire(f.home.path()).unwrap();
        tick(f.home.path(), Utc::now()).await.unwrap();
        let row = broker.get(&approval).await.unwrap().unwrap();
        assert_eq!(row.status, crate::approval::ApprovalStatus::Pending);
        assert!(row.decided_by.is_none());
        // Protect the production dependency boundary as well as the outcome.
        let implementation = include_str!("timeout.rs").split("#[cfg(test)]").next().unwrap();
        assert!(!implementation.contains("ApprovalBroker") && !implementation.contains("ActionGrant"));
    }

    #[tokio::test]
    async fn approval_required_tool_in_default_turn_still_files_card() {
        let f = Fixture::new(Kind::Chat).await;
        let path = f.home.path().join("agents/worker/agent.toml");
        let raw = std::fs::read_to_string(&path).unwrap();
        let mut doc: toml::Value = raw.parse().unwrap();
        doc.as_table_mut().unwrap().entry("capabilities").or_insert_with(|| toml::Value::Table(toml::Table::new()))
            .as_table_mut().unwrap().insert("approval_required_tools".into(), toml::Value::Array(vec![toml::Value::String("write_file".into())]));
        std::fs::write(&path, toml::to_string(&doc).unwrap()).unwrap();
        duduclaw_core::gateway_instance::acquire(f.home.path()).unwrap();
        tick(f.home.path(), Utc::now()).await.unwrap();
        let ask = f.store.get(&f.ask.id).unwrap().unwrap();
        assert!(super::super::chat::answer_prompt(&ask).contains("by=\"timeout\""));
        let broker = crate::approval::ApprovalBroker::open(f.home.path()).unwrap();
        super::super::resume::RESOLVED.scope(ask.id.clone(), async {
            assert!(crate::approval::tool_requires_approval(path.parent().unwrap(), "write_file"));
            assert!(matches!(crate::approval::resolve_action_gate(true, false, None), crate::approval::ActionGate::RequireApproval));
            let approval = broker.request("worker", "mcp_call", "Write requires approval",
                serde_json::json!({"name":"write_file","arguments":{"path":"report.txt","content":"test"}}), 300).await.unwrap();
            assert_eq!(broker.poll(&approval).await.unwrap(), crate::approval::ApprovalStatus::Pending);
        }).await;
    }

    #[tokio::test]
    async fn timeout_notice_failure_withholds_resume_and_clear_cancels() {
        let f = Fixture::new(Kind::Chat).await;
        duduclaw_core::gateway_instance::acquire(f.home.path()).unwrap();
        // Live source still exists, but its owner no longer has access.
        f.users.bind_agent(&f.user, "worker", duduclaw_auth::AccessLevel::Viewer).unwrap();
        // Admin bypasses employee ACL; move ownership to exercise delivery denial.
        f.sessions.acquire().await.execute("UPDATE sessions SET owner_user_id=?2 WHERE id=?1", params![f.session, f.other]).unwrap();
        tick(f.home.path(), Utc::now()).await.unwrap();
        assert!(!notice_sent(f.home.path(), &f.ask.id).unwrap());
        assert_eq!(f.store.connection().unwrap().query_row("SELECT count(*) FROM owner_ask_chat_resume", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        f.sessions.acquire().await.execute("UPDATE sessions SET archived_at='cleared' WHERE id=?1", [&f.session]).unwrap();
        tick(f.home.path(), Utc::now()).await.unwrap();
        assert_eq!(f.store.get(&f.ask.id).unwrap().unwrap().state, State::Cancelled);
    }

    #[tokio::test]
    async fn disabling_defaults_after_resolution_withholds_continuation() {
        let f = Fixture::new(Kind::Chat).await;
        let resolved = f.store.timeout(&f.ask.id, Utc::now()).unwrap().unwrap();
        mark_notice_sent(f.home.path(), &f.ask.id).unwrap();
        assert!(continuation_ready(f.home.path(), &f.ask.id).unwrap());
        std::fs::write(f.home.path().join("config.toml"), "[owner_ask]\ntimeout_action='pause'\n").unwrap();
        assert!(!continuation_ready(f.home.path(), &f.ask.id).unwrap());
        assert!(super::super::resume::enqueue(f.home.path(), &resolved).is_err());
        assert_eq!(f.store.get(&f.ask.id).unwrap().unwrap().state, State::TimeoutPaused);
        assert!(!notice_sent(f.home.path(), &f.ask.id).unwrap());
        let totals = f.store.daily(Utc::now().date_naive() - chrono::Duration::days(1), Utc::now().date_naive()).unwrap();
        assert_eq!(totals.iter().map(|d| d.timeout_default).sum::<i64>(), 0);
        assert_eq!(totals.iter().map(|d| d.timeout_paused).sum::<i64>(), 1);
    }

    #[tokio::test]
    async fn corrupt_agent_config_after_resolution_withholds_continuation() {
        let f = Fixture::new(Kind::Chat).await;
        let resolved = f.store.timeout(&f.ask.id, Utc::now()).unwrap().unwrap();
        assert_eq!(resolved.state, State::TimeoutDefault);
        mark_notice_sent(f.home.path(), &f.ask.id).unwrap();
        super::super::resume::enqueue(f.home.path(), &resolved).unwrap();
        let path = f.home.path().join("agents/worker/agent.toml");
        std::fs::write(&path, "[owner_ask]\ntimeout_action='pause'\n").unwrap();
        std::fs::write(path, "[owner_ask\n").unwrap();
        // Revalidate even when the continuation was queued before the change.
        assert!(!continuation_ready(f.home.path(), &f.ask.id).unwrap());
        assert!(super::super::resume::enqueue(f.home.path(), &resolved).is_err());
        assert_eq!(f.store.get(&f.ask.id).unwrap().unwrap().state, State::TimeoutPaused);
        assert!(!notice_sent(f.home.path(), &f.ask.id).unwrap());
    }

    #[tokio::test]
    async fn corrupt_agent_config_blocks_schedule_resume_prompt() {
        let f = Fixture::new(Kind::Schedule).await;
        let resolved = f.store.timeout(&f.ask.id, Utc::now()).unwrap().unwrap();
        assert_eq!(resolved.state, State::TimeoutDefault);
        mark_notice_sent(f.home.path(), &f.ask.id).unwrap();
        assert!(continuation_ready(f.home.path(), &f.ask.id).unwrap());
        let run = super::super::schedule::Run {
            id: "claimed-run".into(), schedule_id: f.ask.ref_id.clone(), agent_id: f.ask.agent_id.clone(),
            source: f.ask.execution_source.clone().unwrap(), prompt: "Continue the report".into(),
            prior_attempt: String::new(), ask_id: Some(f.ask.id.clone()),
        };
        std::fs::write(f.home.path().join("agents/worker/agent.toml"), "[owner_ask\n").unwrap();
        assert!(super::super::schedule::resume_prompt(f.home.path(), &run).is_err());
        assert_eq!(f.store.get(&f.ask.id).unwrap().unwrap().state, State::TimeoutPaused);
    }

    #[tokio::test]
    async fn timeout_pause_never_queues_chat_continuation() {
        let f = Fixture::new(Kind::Chat).await;
        std::fs::write(f.home.path().join("config.toml"), "[owner_ask]\ntimeout_action='pause'\n").unwrap();
        duduclaw_core::gateway_instance::acquire(f.home.path()).unwrap();
        tick(f.home.path(), Utc::now()).await.unwrap();
        assert_eq!(f.store.get(&f.ask.id).unwrap().unwrap().state, State::TimeoutPaused);
        assert!(f.sessions.get_messages(&f.session).await.unwrap().iter().any(|r| r.content.contains("AI 已停下")));
        assert_eq!(f.store.connection().unwrap().query_row("SELECT count(*) FROM owner_ask_chat_resume", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    }
}
