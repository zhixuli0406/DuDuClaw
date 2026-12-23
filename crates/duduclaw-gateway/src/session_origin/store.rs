//! `sessions` origin columns: idempotent migration, the stamping
//! `get_or_create_with_origin`, and a read accessor.
//!
//! Stamping rule: the first non-NULL `origin_kind` wins and is never
//! overwritten. A row created before the columns existed (NULL) is stamped by
//! the next live turn on it (a WebChat resume is only allowed for the
//! session's owner, so that turn's origin is the row's) or by the
//! [`super::backfill`].

use duduclaw_core::error::{DuDuClawError, Result};
use rusqlite::{Connection, OptionalExtension, params};

use super::{OriginKind, SessionOrigin};
use crate::session::{Session, SessionManager};

/// Add the origin columns and their index. Errors from `ALTER TABLE` mean the
/// column already exists (same convention as the other `sessions`
/// migrations); the index statement is idempotent.
pub(crate) fn migrate(conn: &Connection) {
    for sql in [
        // webchat_user | webchat_visitor | channel | public_visitor | internal | unknown
        "ALTER TABLE sessions ADD COLUMN origin_kind TEXT",
        // only for webchat_user
        "ALTER TABLE sessions ADD COLUMN owner_user_id TEXT",
        // when the origin was stamped (RFC 3339)
        "ALTER TABLE sessions ADD COLUMN origin_at TEXT",
        "ALTER TABLE sessions ADD COLUMN inbound_route_owner TEXT",
    ] {
        let _ = conn.execute(sql, []);
    }
    if let Err(e) = conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_sessions_agent_origin
            ON sessions(agent_id, origin_kind, owner_user_id, last_active)",
        [],
    ) {
        tracing::warn!("sessions origin index not created: {e}");
    }
}

/// Insert a session row with `origin` (no-op when the row exists), then
/// (when `stamp_existing`) stamp `origin` onto an existing row of the same
/// agent whose origin is still NULL.
pub(crate) fn insert_or_stamp(
    conn: &Connection,
    session_id: &str,
    agent_id: &str,
    origin: &SessionOrigin,
    stamp_existing: bool,
    now: &str,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO sessions
             (id, agent_id, summary, total_tokens, last_active, model, created_at,
              origin_kind, owner_user_id, origin_at)
         VALUES (?1, ?2, '', 0, ?3, 'auto', ?3, ?4, ?5, ?3)",
        params![
            session_id,
            agent_id,
            now,
            origin.kind().as_str(),
            origin.owner_user_id()
        ],
    )?;
    if stamp_existing {
        conn.execute(
            "UPDATE sessions SET origin_kind = ?3, owner_user_id = ?4, origin_at = ?5
             WHERE id = ?1 AND agent_id = ?2 AND origin_kind IS NULL",
            params![
                session_id,
                agent_id,
                origin.kind().as_str(),
                origin.owner_user_id(),
                now
            ],
        )?;
    }
    Ok(())
}

pub(crate) fn select_session(conn: &Connection, session_id: &str) -> Result<Session> {
    conn.query_row(
        "SELECT id, agent_id, summary, total_tokens, last_active, model,
                COALESCE(lineage, 1), created_at
         FROM sessions WHERE id = ?1",
        params![session_id],
        |row| {
            Ok(Session {
                id: row.get(0)?,
                agent_id: row.get(1)?,
                summary: row.get(2)?,
                total_tokens: row.get(3)?,
                last_active: row.get(4)?,
                model: row.get(5)?,
                lineage: row.get::<_, i64>(6)?.max(1) as u32,
                created_at: row.get(7)?,
            })
        },
    )
    .map_err(|e| DuDuClawError::Gateway(e.to_string()))
}

/// Read the stored origin. `Ok(None)` when the row does not exist or its
/// origin is still NULL (not yet stamped or backfilled).
pub(crate) fn read_origin(conn: &Connection, session_id: &str) -> Result<Option<SessionOrigin>> {
    let row: Option<(Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT origin_kind, owner_user_id FROM sessions WHERE id = ?1",
            params![session_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| DuDuClawError::Gateway(e.to_string()))?;
    Ok(row.and_then(|(kind, owner)| {
        let kind = OriginKind::parse(kind.as_deref()?);
        Some(match (kind, owner) {
            (OriginKind::WebchatUser, Some(owner)) => SessionOrigin::webchat_user(&owner),
            // A webchat_user row without an owner cannot be attributed.
            (OriginKind::WebchatUser, None) => SessionOrigin::unknown(),
            (kind, _) => SessionOrigin::of_kind(kind),
        })
    }))
}

impl SessionManager {
    /// An absent session can be started by the selected agent. An existing
    /// session can only be reused by its recorded agent. Read no transcript.
    pub(crate) async fn session_matches_agent(
        &self,
        session_id: &str,
        agent_id: &str,
    ) -> Result<bool> {
        Ok(self.existing_session_agent(session_id).await?.is_none_or(|owner| owner == agent_id))
    }

    pub(crate) async fn existing_session_agent(&self, session_id: &str) -> Result<Option<String>> {
        let conn = self.acquire().await;
        conn.query_row(
                "SELECT agent_id FROM sessions WHERE id = ?1",
                [session_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| DuDuClawError::Gateway(error.to_string()))
    }

    pub(crate) async fn session_matches_inbound_route(&self, session_id: &str, agent: &str, owner: &str) -> Result<bool> {
        let conn = self.acquire().await;
        Ok(inbound_identity(&conn, session_id).map_err(|error| DuDuClawError::Gateway(error.to_string()))?
            .is_none_or(|(id, _, stamp)| id == agent && stamp.as_deref() == Some(owner)))
    }

    /// Read only an existing conversation owned by this exact admitted route.
    pub(crate) async fn existing_routed_session_status(
        &self, route: &crate::channel_routes::InboundRoute,
    ) -> Result<Option<(String, u32, String)>> {
        let conn = self.acquire().await;
        conn.query_row(
            "SELECT created_at, total_tokens, last_active FROM sessions
             WHERE id = ?1 AND agent_id = ?2 AND inbound_route_owner = ?3",
            params![route.session_id(), route.agent(), route.owner_digest()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).optional().map_err(|error| DuDuClawError::Gateway(error.to_string()))
    }

    /// Open the exact route history. Old provider-addressed rows stay where
    /// they are, even when an app or sender first appears after upgrade.
    pub(crate) async fn prepare_inbound_session(
        &self,
        home: &std::path::Path,
        session: &str,
        route: &crate::channel_routes::InboundRoute,
    ) -> Result<Session> {
        if route.session_id() != session {
            return Err(DuDuClawError::Gateway("channel conversation authority does not match".into()));
        }
        let mut guard = self.acquire().await;
        crate::channel_routes::commit_local(home, route, || {
            let tx = guard
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(|error| error.to_string())?;
            let agent = route.agent();
            crate::isolation_label_stores::check_label_writable_at(&tx, agent)?;
            let now = chrono::Utc::now();
            let owner = route.owner_digest();
            let identity = inbound_identity(&tx, session).map_err(|error| error.to_string())?;
            if identity.is_some_and(|(id, _, stamp)| {
                id != agent || stamp.as_deref() != Some(owner.as_str())
            }) {
                return Err("channel conversation authority does not match".into());
            }
            SessionManager::repair_stuck_clear(&tx, session).map_err(|error| error.to_string())?;
            let origin = SessionOrigin::of_kind(OriginKind::Channel);
            insert_or_stamp(&tx, session, agent, &origin, false, &now.to_rfc3339())
                .map_err(|error| error.to_string())?;
            tx.execute(
                "UPDATE sessions SET inbound_route_owner=?2 WHERE id=?1 AND agent_id=?3",
                params![session, owner, agent],
            )
            .map_err(|error| error.to_string())?;
            let row = select_session(&tx, session).map_err(|error| error.to_string())?;
            if row.agent_id != agent {
                return Err("channel conversation authority does not match".into());
            }
            tx.commit().map_err(|error| error.to_string())?;
            Ok(row)
        })
        .map_err(DuDuClawError::Gateway)
    }

    #[cfg(test)]
    pub(crate) async fn get_or_create_routed_session(&self, session_id: &str, agent_id: &str, owner: &str) -> Result<Session> {
        let origin = SessionOrigin::of_kind(OriginKind::Channel);
        self.create_inner(session_id, agent_id, &origin, true, Some(owner)).await
    }

    /// Get an existing session or create a new one, recording where it comes
    /// from. The first recorded origin wins: a row that already has one keeps
    /// it; a legacy row (NULL origin) of the same agent takes `origin`.
    ///
    /// Same race-free INSERT OR IGNORE + SELECT and the same cross-agent
    /// check as [`SessionManager::get_or_create`].
    pub async fn get_or_create_with_origin(
        &self,
        session_id: &str,
        agent_id: &str,
        origin: &SessionOrigin,
    ) -> Result<Session> {
        self.create_inner(session_id, agent_id, origin, true, None).await
    }

    /// Shared body of `get_or_create` (origin `unknown` on insert only, never
    /// stamping a legacy row so the backfill can still classify it) and
    /// [`Self::get_or_create_with_origin`].
    ///
    /// One IMMEDIATE transaction: the returned [`Session::created_at`] is the
    /// identity of exactly the row this call created or loaded (the turn
    /// generation — no clear can slip in between). RM-173: a user clear left
    /// at this id ([`crate::session::STUCK_USER_CLEAR`]) is moved away first,
    /// so the turn starts a fresh conversation without the cleared context.
    pub(crate) async fn create_inner(
        &self,
        session_id: &str,
        agent_id: &str,
        origin: &SessionOrigin,
        stamp_existing: bool,
        inbound_owner: Option<&str>,
    ) -> Result<Session> {
        let mut guard = self.acquire().await;
        // F6h writer gate (protected mode only): no session for a tombstoned
        // label — checked before RM-173's stuck-clear repair writes anything.
        crate::isolation_label_stores::check_label_writable_at(&guard, agent_id).map_err(DuDuClawError::Gateway)?;
        let now = chrono::Utc::now().to_rfc3339();
        let tx = guard
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| DuDuClawError::Gateway(format!("begin transaction: {e}")))?;
        if let Some(moved) = SessionManager::repair_stuck_clear(&tx, session_id)? {
            tracing::info!(
                session_id, cleared_to = %moved,
                "user clear left at its original id moved before a new turn"
            );
        }
        let stamp = match inbound_owner {
            Some(owner) => match inbound_identity(&tx, session_id).map_err(|e| DuDuClawError::Gateway(e.to_string()))? {
                Some((id, _, recorded)) if id != agent_id || recorded.as_deref() != Some(owner) => {
                    return Err(DuDuClawError::Gateway("channel conversation authority does not match".into()));
                }
                Some(_) => None,
                None => Some(owner),
            },
            None => None,
        };
        insert_or_stamp(&tx, session_id, agent_id, origin, stamp_existing, &now)
            .map_err(|e| DuDuClawError::Gateway(e.to_string()))?;
        if let Some(owner) = stamp {
            tx.execute("UPDATE sessions SET inbound_route_owner=?2 WHERE id=?1", params![session_id, owner])
                .map_err(|e| DuDuClawError::Gateway(e.to_string()))?;
        }
        let session = select_session(&tx, session_id)?;
        // Verify the session belongs to the expected agent to prevent session
        // hijacking across agents (e.g. two agents racing with the same session_id).
        if session.agent_id != agent_id {
            return Err(DuDuClawError::Gateway(format!(
                "Session '{session_id}' belongs to agent '{}', not '{agent_id}'",
                session.agent_id
            )));
        }
        tx.commit()
            .map_err(|e| DuDuClawError::Gateway(format!("commit transaction: {e}")))?;
        Ok(session)
    }

    /// The stored origin of `session_id` (`None`: no row, or not stamped yet).
    pub async fn session_origin(&self, session_id: &str) -> Result<Option<SessionOrigin>> {
        let conn = self.acquire().await;
        read_origin(&conn, session_id)
    }
}

pub(crate) fn inbound_identity(conn: &Connection, session: &str) -> rusqlite::Result<Option<(String, String, Option<String>)>> {
    conn.query_row("SELECT agent_id, created_at, inbound_route_owner FROM sessions WHERE id=?1", [session],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).optional()
}

pub(crate) fn open_existing_sessions(
    home: &std::path::Path,
    mode: rusqlite::OpenFlags,
) -> std::result::Result<Connection, String> {
    #[cfg(target_os = "macos")]
    let home = crate::fs_safe::sqlite::canonical_home(home)
        .map_err(|_| "session database unavailable")?;
    let path = home.join("sessions.db");
    let meta = std::fs::symlink_metadata(&path).map_err(|_| "session database unavailable")?;
    if !meta.file_type().is_file() {
        return Err("session database unavailable".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 || meta.mode() & 0o022 != 0 {
            return Err("session database unavailable".into());
        }
    }
    Connection::open_with_flags(path, mode | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW)
        .map_err(|_| "session database unavailable".into())
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::open_existing_sessions;
    use rusqlite::{Connection, OpenFlags};
    use std::os::unix::fs::symlink;

    #[test]
    fn existing_sessions_accepts_system_alias_and_refuses_user_symlinks() {
        let home = tempfile::tempdir_in("/tmp").unwrap();
        let database = home.path().join("sessions.db");
        Connection::open(&database)
            .unwrap()
            .execute_batch("CREATE TABLE sessions (id TEXT);")
            .unwrap();
        let mode = OpenFlags::SQLITE_OPEN_READ_ONLY;
        assert!(Connection::open_with_flags(&database, mode | OpenFlags::SQLITE_OPEN_NOFOLLOW).is_err());
        assert!(open_existing_sessions(home.path(), mode).is_ok());

        let link = home.path().join("linked-home");
        symlink(home.path(), &link).unwrap();
        assert!(open_existing_sessions(&link, mode).is_err());

        let target = home.path().join("real-sessions.db");
        std::fs::rename(&database, &target).unwrap();
        symlink(&target, &database).unwrap();
        assert!(open_existing_sessions(home.path(), mode).is_err());
    }
}

pub(crate) fn inbound_generation_matches(home: &std::path::Path, session: &str, agent: &str, owner: &str, generation: &str) -> bool {
    open_existing_sessions(home, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok()
        .and_then(|conn| inbound_identity(&conn, session).ok().flatten())
        .is_some_and(|(id, epoch, stamp)| id == agent && epoch == generation && stamp.as_deref() == Some(owner))
}

/// Pin the stored row while local media becomes visible to the employee.
pub(crate) fn commit_inbound_generation<T>(
    home: &std::path::Path,
    session: &str,
    agent: &str,
    owner: &str,
    generation: &str,
    publish: impl FnOnce() -> std::result::Result<T, String>,
) -> std::result::Result<T, String> {
    let mut conn = open_existing_sessions(home, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|_| "attachment session unavailable")?;
    let identity = inbound_identity(&tx, session).map_err(|_| "attachment session unavailable")?;
    if !identity.is_some_and(|(id, epoch, stamp)| {
        id == agent && epoch == generation && stamp.as_deref() == Some(owner)
    }) {
        return Err("attachment session changed".into());
    }
    publish()
}
