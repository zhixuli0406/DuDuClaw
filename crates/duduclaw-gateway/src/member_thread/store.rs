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

pub(super) fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version == 1 { return Ok(()); }
    if version != 0 { return Err(rusqlite::Error::InvalidQuery); }
    conn.execute_batch("PRAGMA journal_mode=WAL;")?;
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    let version: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version == 1 { return Ok(()); }
    if version != 0 { return Err(rusqlite::Error::InvalidQuery); }
    let tables: i64 = tx.query_row("SELECT count(*) FROM sqlite_master WHERE type='table'", [], |r| r.get(0))?;
    if tables != 0 { return Err(rusqlite::Error::InvalidQuery); }
    tx.execute_batch("CREATE TABLE IF NOT EXISTS member_threads (
        id TEXT PRIMARY KEY NOT NULL, user_id TEXT NOT NULL, agent_id TEXT NOT NULL,
        anchor_session TEXT NOT NULL UNIQUE, created_at TEXT NOT NULL,
        UNIQUE(user_id, agent_id));
        CREATE TABLE IF NOT EXISTS member_thread_links (
        session_id TEXT PRIMARY KEY NOT NULL,
        thread_id TEXT NOT NULL REFERENCES member_threads(id) ON DELETE CASCADE,
        channel TEXT NOT NULL, since TEXT NOT NULL, linked_at TEXT NOT NULL,
        last_verified_at TEXT NOT NULL);
        CREATE INDEX IF NOT EXISTS member_thread_links_thread ON member_thread_links(thread_id);
        CREATE TABLE IF NOT EXISTS member_presence (
        user_id TEXT NOT NULL, agent_id TEXT NOT NULL, session_id TEXT NOT NULL,
        surface TEXT NOT NULL, last_inbound_at TEXT NOT NULL,
        PRIMARY KEY(user_id, agent_id, session_id));
        CREATE TABLE IF NOT EXISTS member_thread_migrations (name TEXT PRIMARY KEY NOT NULL);
        INSERT OR IGNORE INTO member_thread_migrations(name) VALUES ('m188_member_threads_v1');
        PRAGMA user_version=1;")?;
    tx.commit()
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

/// This store is separate from the native-resume ledger in run/native/threads.db.
/// Readers never create or migrate a missing/unknown store.
pub(super) fn open(home: &std::path::Path, create: bool) -> Result<Option<Connection>, String> {
    use duduclaw_core::private_sqlite::{self, Access};
    let Some(conn) = private_sqlite::open(home, "threads.db",
        if create { Access::Create } else { Access::ReadWrite }).map_err(|e| e.to_string())?
        else { return Ok(None); };
    conn.busy_timeout(std::time::Duration::from_secs(3)).map_err(|e| e.to_string())?;
    conn.execute_batch("PRAGMA foreign_keys=ON;").map_err(|e| e.to_string())?;
    if create { migrate(&conn).map_err(|e| e.to_string())?; }
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).map_err(|e| e.to_string())?;
    if version != 1 { return Err("unsupported member thread schema".into()); }
    let migrations: Vec<String> = conn.prepare("SELECT name FROM member_thread_migrations")
        .and_then(|mut s| s.query_map([], |r| r.get(0))?.collect()).map_err(|e| e.to_string())?;
    if migrations != ["m188_member_threads_v1"] { return Err("unsupported member thread migration".into()); }
    Ok(Some(conn))
}

pub(super) fn presence(conn: &Connection, user: &str, agent: &str) -> rusqlite::Result<Vec<MemberPresence>> {
    let mut stmt = conn.prepare("SELECT user_id,agent_id,session_id,surface,last_inbound_at
        FROM member_presence WHERE user_id=?1 AND agent_id=?2 ORDER BY last_inbound_at DESC,session_id")?;
    stmt.query_map(params![user, agent], |r| Ok(MemberPresence {
        user_id: r.get(0)?, agent_id: r.get(1)?, session_id: r.get(2)?,
        surface: r.get(3)?, last_inbound_at: r.get(4)?,
    }))?.collect()
}
