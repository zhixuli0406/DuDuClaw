//! Member/employee thread metadata. Transcript merging and RPC authorization
//! live in their callers; all metadata reads revalidate current ownership.
mod link;
mod store;

pub(crate) use store::{MemberPresence, MemberThread, ThreadLink};
use std::path::Path;

/// Missing keys default ON only in a readable, regular, valid config (C4).
/// Disabling own-channel history also disables threads and presence.
pub(crate) fn configured(home: &Path) -> bool {
    let path = home.join("config.toml");
    let Ok(meta) = std::fs::symlink_metadata(&path) else { return false; };
    if !meta.is_file() || meta.file_type().is_symlink() { return false; }
    let Ok(raw) = std::fs::read_to_string(path) else { return false; };
    let Ok(table) = raw.parse::<toml::Table>() else { return false; };
    match table.get("people") {
        None => true,
        Some(toml::Value::Table(people)) => ["member_threads", "own_channel_history"].iter()
            .all(|key| people.get(*key).map_or(true, |value| value.as_bool() == Some(true))),
        Some(_) => false,
    }
}

#[cfg(test)]
mod tests;

use duduclaw_auth::UserContext;
use rusqlite::{Connection, params};
use crate::history_privacy::Class;
use crate::session::SessionManager;
use crate::session_origin::SessionOrigin;

fn reader(home: &Path, user: &UserContext) -> Result<link::Authority, String> {
    if user.member_key_id.is_some() || user.requires_password_change() {
        return Err("member threads unavailable".into());
    }
    link::Authority::load(home, &user.user_id)
}

fn ensure_thread(conn: &Connection, sessions: &Connection, user: &str, agent: &str,
    now: &str) -> Result<MemberThread, String> {
    if !duduclaw_core::is_valid_agent_id(agent) { return Err("invalid employee".into()); }
    crate::isolation_label_stores::check_label_writable_at(sessions, agent)?;
    let thread = match store::thread(conn, user, agent).map_err(|e| e.to_string())? {
        Some(thread) => thread,
        None => {
            let id = uuid::Uuid::new_v4().to_string();
            let thread = MemberThread { anchor_session: link::anchor_id(user, agent, &id),
                id, user_id: user.into(), agent_id: agent.into(), created_at: now.into() };
            conn.execute("INSERT INTO member_threads(id,user_id,agent_id,anchor_session,created_at)
                VALUES (?1,?2,?3,?4,?5)", params![thread.id, user, agent, thread.anchor_session, now])
                .map_err(|e| e.to_string())?;
            thread
        }
    };
    // Never stamp an existing row: a colliding id with unknown/foreign origin
    // must fail rather than be claimed by the thread owner.
    crate::session_origin::store::insert_or_stamp(sessions, &thread.anchor_session, agent,
        &SessionOrigin::webchat_user(user), false, now).map_err(|e| e.to_string())?;
    if !link::anchor_owned(sessions, &thread)? { return Err("thread anchor unavailable".into()); }
    Ok(thread)
}

/// Data-model operation only. RPC callers additionally enforce live employee
/// access and mandatory audit before opening or disclosing a thread.
pub(crate) async fn open(home: &Path, sessions: &SessionManager, user: &UserContext,
    agent: &str) -> Result<MemberThread, String> {
    let authority = reader(home, user)?;
    let mut sessions = sessions.acquire().await;
    let mut conn = store::open(home, true)?.ok_or("member thread store unavailable")?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
    let session_tx = sessions.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let thread = ensure_thread(&tx, &session_tx, &user.user_id, agent, &chrono::Utc::now().to_rfc3339())?;
    authority.recheck(home)?;
    // A failed metadata commit may leave an empty owned anchor, never a link
    // pointing to an uncommitted session. A retry still has one canonical thread.
    session_tx.commit().map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(thread)
}

/// Called only after the shared channel/WebChat pipeline saved the inbound row.
/// The WebChat principal comes from host authentication, never the sender text.
pub(crate) async fn record_turn(home: &Path, sessions: &SessionManager, session: &str,
    agent: &str, sender: &str, message: i64, generation: Option<&str>) {
    let Some(generation) = generation else { return; };
    if !configured(home) { return; }
    let web_user = crate::ccr_runtime::AUTHENTICATED_WEBCHAT_PRINCIPAL.try_with(Clone::clone).ok();
    if record_inbound(home, sessions, session, agent, sender, message, generation, web_user.as_deref()).await.is_err() {
        tracing::warn!("Member thread inbound metadata skipped: authority or store unavailable");
    }
}

#[allow(clippy::too_many_arguments)]
async fn record_inbound(home: &Path, sessions: &SessionManager, session: &str, agent: &str,
    sender: &str, message: i64, generation: &str, web_user: Option<&str>) -> Result<(), String> {
    if !configured(home) { return Ok(()); }
    let mut sessions = sessions.acquire().await;
    let Some(at) = link::inbound_at(&sessions, session, agent, message, generation)? else { return Ok(()); };
    chrono::DateTime::parse_from_rfc3339(&at).map_err(|_| "invalid inbound timestamp")?;
    let origin = link::origin(&sessions, session, agent)?;
    let channel = session.split_once(':').map(|(channel, _)| channel).unwrap_or("");
    let authority = if channel == "webchat" {
        let Some(user) = web_user else { return Ok(()); };
        if !link::web_owned(&sessions, session, agent, user)? { return Ok(()); }
        Some(link::Authority::load(home, user)?)
    } else if link::is_channel(&origin) {
        link::Authority::sender(home, channel, sender)?
    } else { return Ok(()); };
    let mut conn = store::open(home, true)?.ok_or("member thread store unavailable")?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
    let session_tx = sessions.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    // Fence /new, archive and replacement between the initial observation and
    // taking the session write reservation.
    if link::inbound_at(&session_tx, session, agent, message, generation)?.as_deref() != Some(at.as_str()) {
        return Err("inbound session changed".into());
    }
    crate::isolation_label_stores::check_label_writable_at(&session_tx, agent)?;
    if channel == "webchat" {
        let authority = authority.ok_or("webchat authority unavailable")?;
        if !link::web_owned(&session_tx, session, agent, &authority.user.user_id)? {
            return Err("webchat ownership changed".into());
        }
        // Ordinary #conv sessions get presence only, never a thread link.
        store::inbound(&tx, &authority.user.user_id, agent, session, "webchat", &at)
            .map_err(|e| e.to_string())?;
        authority.recheck(home)?;
    } else {
        let current_origin = link::origin(&session_tx, session, agent)?;
        let class = authority.as_ref().map(|a| a.classify(session, current_origin.as_ref()));
        if let (Some(authority), Some(Class::OwnChannel { channel, since })) = (authority, class) {
            let now = chrono::Utc::now().to_rfc3339();
            let thread = ensure_thread(&tx, &session_tx, &authority.user.user_id, agent, &now)?;
            // Reassignment or re-verification starts a fresh link/cutoff and
            // removes presence belonging to the previous binding.
            let previous = store::links(&tx, &thread.id).map_err(|e| e.to_string())?
                .into_iter().find(|l| l.session_id == session);
            if previous.as_ref().is_none_or(|l| l.channel != channel || l.since != since) {
                store::unlink(&tx, session).map_err(|e| e.to_string())?;
            }
            tx.execute("INSERT INTO member_thread_links(session_id,thread_id,channel,since,linked_at,last_verified_at)
                VALUES (?1,?2,?3,?4,?5,?5) ON CONFLICT(session_id) DO UPDATE SET
                last_verified_at=excluded.last_verified_at",
                params![session, thread.id, channel, since, now]).map_err(|e| e.to_string())?;
            store::inbound(&tx, &thread.user_id, agent, session, &channel, &at).map_err(|e| e.to_string())?;
            authority.recheck(home)?;
        } else {
            store::unlink(&tx, session).map_err(|e| e.to_string())?;
        }
    }
    session_tx.commit().map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())
}

#[derive(Debug)]
pub(crate) struct ThreadSnapshot {
    pub thread: MemberThread,
    /// Only currently valid links. Consumers must enforce each `since` in SQL
    /// before loading content and recheck authority before delivering it.
    pub links: Vec<ThreadLink>,
}

/// Revalidate every link on every read. A changed binding epoch is removed,
/// never silently widened to include the channel's earlier history.
pub(crate) async fn read(home: &Path, sessions: &SessionManager, user: &UserContext,
    agent: &str) -> Result<Option<ThreadSnapshot>, String> {
    let authority = reader(home, user)?;
    let sessions = sessions.acquire().await;
    let Some(mut conn) = store::open(home, false)? else { return Ok(None); };
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
    let Some(thread) = store::thread(&tx, &user.user_id, agent).map_err(|e| e.to_string())? else { return Ok(None); };
    if !link::anchor_owned(&sessions, &thread)? {
        for entry in store::links(&tx, &thread.id).map_err(|e| e.to_string())? {
            store::unlink(&tx, &entry.session_id).map_err(|e| e.to_string())?;
        }
        authority.recheck(home)?;
        tx.commit().map_err(|e| e.to_string())?;
        return Err("thread anchor unavailable".into());
    }
    let mut links = Vec::new();
    for mut entry in store::links(&tx, &thread.id).map_err(|e| e.to_string())? {
        if link::valid(&sessions, &authority, &thread, &entry)? {
            entry.last_verified_at = chrono::Utc::now().to_rfc3339();
            tx.execute("UPDATE member_thread_links SET last_verified_at=?2 WHERE session_id=?1",
                params![entry.session_id, entry.last_verified_at]).map_err(|e| e.to_string())?;
            links.push(entry);
        } else {
            store::unlink(&tx, &entry.session_id).map_err(|e| e.to_string())?;
        }
    }
    authority.recheck(home)?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(Some(ThreadSnapshot { thread, links }))
}

/// Presence is also an authority-sensitive destination hint: web ownership and
/// every channel binding are checked afresh, even for standalone web sessions.
pub(crate) async fn presence(home: &Path, sessions: &SessionManager, user: &UserContext,
    agent: &str) -> Result<Vec<MemberPresence>, String> {
    let authority = reader(home, user)?;
    let sessions = sessions.acquire().await;
    let Some(mut conn) = store::open(home, false)? else { return Ok(Vec::new()); };
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
    let thread = store::thread(&tx, &user.user_id, agent).map_err(|e| e.to_string())?;
    let links = thread.as_ref().map(|t| store::links(&tx, &t.id)).transpose()
        .map_err(|e| e.to_string())?.unwrap_or_default();
    let mut valid = Vec::new();
    for entry in store::presence(&tx, &user.user_id, agent).map_err(|e| e.to_string())? {
        let allowed = if entry.surface == "webchat" {
            link::web_owned(&sessions, &entry.session_id, agent, &user.user_id)?
        } else if let Some(thread) = &thread {
            match links.iter().find(|l| l.session_id == entry.session_id && l.channel == entry.surface) {
                Some(l) => link::valid(&sessions, &authority, thread, l)?,
                None => false,
            }
        } else { false };
        if allowed && chrono::DateTime::parse_from_rfc3339(&entry.last_inbound_at).is_ok() {
            valid.push(entry);
        } else {
            tx.execute("DELETE FROM member_presence WHERE user_id=?1 AND agent_id=?2 AND session_id=?3",
                params![user.user_id, agent, entry.session_id]).map_err(|e| e.to_string())?;
        }
    }
    authority.recheck(home)?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(valid)
}

/// Gateway maintenance removes stale links even if nobody opens the thread.
/// Transient users.db failures abort the pass; reads still fail closed.
pub(crate) async fn sweep(home: &Path, sessions: &SessionManager) -> Result<(), String> {
    let pairs: Vec<(String, String)> = {
        let Some(conn) = store::open(home, false)? else { return Ok(()); };
        if !configured(home) {
            conn.execute_batch("BEGIN IMMEDIATE; DELETE FROM member_thread_links;
                DELETE FROM member_presence; COMMIT;").map_err(|e| e.to_string())?;
            return Ok(());
        }
        let mut stmt = conn.prepare("SELECT user_id,agent_id FROM member_threads
            UNION SELECT user_id,agent_id FROM member_presence").map_err(|e| e.to_string())?;
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(|e| e.to_string())?.collect::<rusqlite::Result<_>>().map_err(|e| e.to_string())?
    };
    let users = duduclaw_auth::UserDb::open_read_only(&home.join("users.db"))?;
    let mut failed = false;
    for (id, agent) in pairs {
        match users.live_user_context(&id)? {
            Some(user) if !user.requires_password_change() => {
                failed |= read(home, sessions, &user, &agent).await.is_err();
                failed |= presence(home, sessions, &user, &agent).await.is_err();
            }
            _ => {
                let Some(mut conn) = store::open(home, false)? else { return Ok(()); };
                let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
                tx.execute("DELETE FROM member_thread_links WHERE thread_id IN
                    (SELECT id FROM member_threads WHERE user_id=?1 AND agent_id=?2)", params![id, agent])
                    .map_err(|e| e.to_string())?;
                tx.execute("DELETE FROM member_presence WHERE user_id=?1 AND agent_id=?2", params![id, agent])
                    .map_err(|e| e.to_string())?;
                tx.commit().map_err(|e| e.to_string())?;
            }
        }
    }
    if failed { Err("member thread maintenance incomplete".into()) } else { Ok(()) }
}
