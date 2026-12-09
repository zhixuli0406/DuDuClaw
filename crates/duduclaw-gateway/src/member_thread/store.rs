//! Private SQL primitives. Callers must hold current authority before using them.
use rusqlite::{Connection, OptionalExtension, params};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MemberThread {
    pub id: String,
    pub user_id: String,
    pub agent_id: String,
    pub anchor_session: String,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ThreadLink {
    pub session_id: String,
    pub thread_id: String,
    pub channel: String,
    pub since: String,
    pub linked_at: String,
    pub last_verified_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MemberPresence {
    pub user_id: String,
    pub agent_id: String,
    pub session_id: String,
    pub surface: String,
    pub last_inbound_at: String,
}

pub(super) fn thread(conn: &Connection, user: &str, agent: &str) -> rusqlite::Result<Option<MemberThread>> {
    conn.query_row("SELECT id,user_id,agent_id,anchor_session,created_at FROM member_threads
        WHERE user_id=?1 AND agent_id=?2", params![user, agent], |r| Ok(MemberThread {
            id: r.get(0)?, user_id: r.get(1)?, agent_id: r.get(2)?,
            anchor_session: r.get(3)?, created_at: r.get(4)?,
        })).optional()
}

pub(super) fn links(conn: &Connection, thread: &str) -> rusqlite::Result<Vec<ThreadLink>> {
    let mut stmt = conn.prepare("SELECT session_id,thread_id,channel,since,linked_at,last_verified_at
        FROM member_thread_links WHERE thread_id=?1 ORDER BY session_id")?;
    stmt.query_map([thread], |r| Ok(ThreadLink {
        session_id: r.get(0)?, thread_id: r.get(1)?, channel: r.get(2)?,
        since: r.get(3)?, linked_at: r.get(4)?, last_verified_at: r.get(5)?,
    }))?.collect()
}

pub(super) fn unlink(conn: &Connection, session: &str) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM member_presence WHERE session_id=?1", [session])?;
    conn.execute("DELETE FROM member_thread_links WHERE session_id=?1", [session])?;
    Ok(())
}

pub(super) fn inbound(conn: &Connection, user: &str, agent: &str, session: &str,
    surface: &str, at: &str) -> rusqlite::Result<()> {
    let incoming = chrono::DateTime::parse_from_rfc3339(at).map_err(|_| rusqlite::Error::InvalidQuery)?;
    let previous: Option<String> = conn.query_row("SELECT last_inbound_at FROM member_presence
        WHERE user_id=?1 AND agent_id=?2 AND session_id=?3", params![user, agent, session], |r| r.get(0)).optional()?;
    if let Some(previous) = previous {
        let previous = chrono::DateTime::parse_from_rfc3339(&previous).map_err(|_| rusqlite::Error::InvalidQuery)?;
        if incoming <= previous { return Ok(()); }
    }
    conn.execute("INSERT INTO member_presence(user_id,agent_id,session_id,surface,last_inbound_at)
        VALUES (?1,?2,?3,?4,?5) ON CONFLICT(user_id,agent_id,session_id)
        DO UPDATE SET surface=excluded.surface,last_inbound_at=excluded.last_inbound_at",
        params![user, agent, session, surface, at])?;
    Ok(())
}

/// Use the initialized session pool so metadata shares its WAL, writer gate,
/// busy timeout and transaction with the sessions it describes.
/// Schema changes belong exclusively to SessionManager initialization.
pub(super) async fn open(sessions: &crate::session::SessionManager)
    -> Result<tokio::sync::MutexGuard<'_, Connection>, String> {
    let conn = sessions.acquire().await;
    let migrated: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM session_migrations WHERE name='m188_member_threads_v1')",
        [], |r| r.get(0),
    ).map_err(|e| e.to_string())?;
    if !migrated { return Err("unsupported member thread migration".into()); }
    Ok(conn)
}

pub(super) fn presence(conn: &Connection, user: &str, agent: &str) -> rusqlite::Result<Vec<MemberPresence>> {
    let mut stmt = conn.prepare("SELECT user_id,agent_id,session_id,surface,last_inbound_at
        FROM member_presence WHERE user_id=?1 AND agent_id=?2 ORDER BY last_inbound_at DESC,session_id")?;
    stmt.query_map(params![user, agent], |r| Ok(MemberPresence {
        user_id: r.get(0)?, agent_id: r.get(1)?, session_id: r.get(2)?,
        surface: r.get(3)?, last_inbound_at: r.get(4)?,
    }))?.collect()
}
