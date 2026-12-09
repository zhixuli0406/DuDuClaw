//! Chat continuation queue. The same guarded reply path handles owner and
//! timeout answers; no grants or earlier runtime scopes are restored.
use std::{path::Path, sync::Arc};
use super::{chat::REFUSED, store::{Ask, Store}, state::State};
use crate::channel_reply::ReplyContext;

tokio::task_local! { pub(super) static RESOLVED: String; }

pub(super) fn migrate(tx: &rusqlite::Transaction<'_>) -> Result<(), String> {
    tx.execute_batch("CREATE TABLE IF NOT EXISTS owner_ask_chat_resume (
        ask_id TEXT PRIMARY KEY, state TEXT NOT NULL CHECK(state IN ('pending','claimed','recorded','done')));
        CREATE TRIGGER IF NOT EXISTS owner_ask_chat_resume_delete AFTER DELETE ON owner_asks
            BEGIN DELETE FROM owner_ask_chat_resume WHERE ask_id=OLD.id; END;")
        .map_err(|e| e.to_string())
}

pub(crate) fn enqueue(home: &Path, ask: &Ask) -> Result<(), String> {
    if ask.kind != "chat" || !matches!(ask.state, State::AnsweredOption | State::AnsweredText | State::TimeoutDefault) {
        return Err(REFUSED.into());
    }
    if ask.state == State::TimeoutDefault && !super::timeout::continuation_ready(home, &ask.id)? { return Err(REFUSED.into()); }
    Store::existing(home)?.connection()?.execute("INSERT OR IGNORE INTO owner_ask_chat_resume(ask_id,state) VALUES (?1,'pending')",
        [&ask.id]).map_err(|e| e.to_string())?;
    Ok(())
}

pub(super) fn claimed(home: &Path, id: &str) -> Result<bool, String> {
    Store::existing(home)?.connection()?.query_row("SELECT EXISTS(SELECT 1 FROM owner_ask_chat_resume WHERE ask_id=?1 AND state='claimed')",
        [id], |r| r.get(0)).map_err(|e| e.to_string())
}

pub(super) fn record(home: &Path, id: &str) -> Result<(), String> {
    let n = Store::existing(home)?.connection()?.execute("UPDATE owner_ask_chat_resume SET state='recorded' WHERE ask_id=?1 AND state='claimed'",
        [id]).map_err(|e| e.to_string())?;
    if n != 1 { return Err(REFUSED.into()); }
    Ok(())
}

pub(crate) fn spawn(ctx: Arc<ReplyContext>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let deadlines = async {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                if let Err(error) = super::timeout::tick(&ctx.home_dir, chrono::Utc::now()).await {
                    tracing::warn!(%error, "owner question deadline tick failed");
                }
            }
        };
        let continuations = async {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                if let Err(error) = tick(&ctx).await { tracing::warn!(%error, "owner question continuation failed"); }
            }
        };
        // A long model turn must not delay other questions' deadlines.
        tokio::join!(deadlines, continuations);
    })
}

async fn tick(ctx: &ReplyContext) -> Result<(), String> {
    let home = &ctx.home_dir;
    if !duduclaw_core::gateway_instance::held(home)
        || !crate::fs_safe::sqlite::database_path(home, super::store::DATABASE).exists() { return Ok(()); }
    let store = Store::existing(home)?;
    let ids: Vec<String> = {
        let conn = store.connection()?;
        let mut stmt = conn.prepare("SELECT ask_id FROM owner_ask_chat_resume WHERE state='pending' LIMIT 100").map_err(|e| e.to_string())?;
        let rows = stmt.query_map([], |r| r.get(0)).map_err(|e| e.to_string())?;
        rows.collect::<rusqlite::Result<_>>().map_err(|e| e.to_string())?
    };
    for id in ids {
        if !duduclaw_core::gateway_instance::held(home) { break; }
        let n = store.connection()?.execute("UPDATE owner_ask_chat_resume SET state='claimed' WHERE ask_id=?1 AND state='pending'", [&id])
            .map_err(|e| e.to_string())?;
        if n != 1 { continue; }
        // At-most-once: a crash after entering a runtime never replays its effects.
        let (result, cleanup) = crate::channel_reply::with_delivery_cleanup(run(ctx, &id)).await;
        store.connection()?.execute("UPDATE owner_ask_chat_resume SET state='done' WHERE ask_id=?1", [&id]).map_err(|e| e.to_string())?;
        if let Err(error) = result.and(cleanup) { tracing::warn!(ask_id = %id, %error, "owner answer continuation refused"); }
    }
    Ok(())
}

async fn run(ctx: &ReplyContext, id: &str) -> Result<(), String> {
    let home = &ctx.home_dir;
    let ask = Store::existing(home)?.get(id)?.ok_or(REFUSED)?;
    let target = super::surface::candidates(home, &ask, chrono::Utc::now()).await?.into_iter().next().ok_or(REFUSED)?;
    let session = ask.session_id.as_deref().ok_or(REFUSED)?;
    let user = ask.owner_user_id.as_deref().ok_or(REFUSED)?;
    if ask.state == State::TimeoutDefault && !super::timeout::continuation_ready(home, id)? { return Err(REFUSED.into()); }
    let generation = Store::existing(home)?.chat_generation(id)?.ok_or(REFUSED)?;
    if ctx.session_manager.turn_generation(session).await.map_err(|e| e.to_string())?.as_deref() != Some(generation.as_str()) {
        Store::existing(home)?.cancel_resolved(id, chrono::Utc::now())?;
        return Err(REFUSED.into());
    }
    if target.channel == "webchat" {
        let db = Arc::new(crate::decision_notify::open_user_db_read_only(home)?.ok_or(REFUSED)?);
        let acl = db.acl_generation()?;
        let policy = crate::webchat::access::authorize_resume_target(ctx, db.clone(), user, &ask.agent_id).await.map_err(|_| REFUSED)?;
        return crate::webchat::MAIN_CREDENTIAL_ORIGIN.scope(duduclaw_auth::acl::ContextOrigin::DashboardSession,
            crate::ccr_runtime::AUTHENTICATED_WEBCHAT_PRINCIPAL.scope(user.into(), RESOLVED.scope(id.into(), async {
                let reply = crate::channel_reply::build_guarded_reply_for_agent(super::chat::RESUME, ctx,
                    &ask.agent_id, session, user, None).await;
                if claimed(home, id)? || !reply.still_valid().await { reply.refuse_delivery(); return Err(REFUSED.into()); }
                reply.persist_webchat(&ctx.session_manager, session, &reply.text).await.map_err(|_| REFUSED)?;
                reply.publish_webchat(&ctx.session_manager, session, &db, acl, &policy, &tokio_util::sync::CancellationToken::new())
                    .await.map_err(|_| REFUSED)?;
                Ok(())
            }))).await;
    }
    let principal = target.principal.as_deref().ok_or(REFUSED)?;
    let attestation = if target.channel == "googlechat" {
        crate::ccr_runtime::OneToOneAttestation::googlechat_dm(
            crate::googlechat_conversation::space_from_session(session).ok_or(REFUSED)?, principal)
    } else if target.channel == "discord" && target.private_turn {
        crate::ccr_runtime::OneToOneAttestation::discord_dm(&target.chat, principal)
    } else { None };
    let context = crate::approval::DecisionContext {
        channel: target.channel.clone(), account_id: target.account_id.clone().ok_or(REFUSED)?,
        conversation_id: if target.channel == "slack" {
            target.thread.as_ref().map(|t| format!("{}:{t}", target.chat)).unwrap_or_else(|| target.chat.clone())
        } else { target.chat.clone() },
        principal_id: principal.into(),
    };
    context.validate().map_err(|_| REFUSED)?;
    crate::approval::CURRENT_DECISION_CONTEXT.scope(Some(context),
    crate::ccr_runtime::ATTESTED_ONE_TO_ONE.scope(attestation, RESOLVED.scope(id.into(), async {
        let reply = crate::channel_reply::build_guarded_reply_for_agent(super::chat::RESUME, ctx,
            &ask.agent_id, session, principal, None).await;
        if claimed(home, id)? || !reply.still_valid().await { reply.refuse_delivery(); return Err(REFUSED.into()); }
        for chunk in crate::channel_format::split_text(&reply.text, 1800) {
            if !reply.still_valid().await { reply.refuse_delivery(); return Err(REFUSED.into()); }
            if let Err(error) = super::channel::send(home, &ask, &target, &chunk, false).await {
                reply.refuse_delivery(); return Err(error);
            }
        }
        Ok(())
    }))).await
}
