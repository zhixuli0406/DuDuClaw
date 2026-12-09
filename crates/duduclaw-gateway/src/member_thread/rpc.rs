//! RPC snapshots: ownership, links, transcript and audit share one transaction.
use super::*;
use duduclaw_auth::UserDb;
use rusqlite::OptionalExtension;

pub(crate) enum Selection<'a> {
    List,
    Open(&'a str),
    History(&'a str),
}

/// The callback projects only validated sources and performs mandatory audit.
/// Reserve users.db before the sessions.db write lock, as in continuation.
/// No callback may await or re-enter `users` while its generation lease is held.
pub(crate) async fn with_snapshot<T>(home: &Path, sessions: &SessionManager,
    user: &UserContext, users: &UserDb, selection: Selection<'_>,
    project: impl FnOnce(&Connection, Vec<ThreadSnapshot>) -> Result<T, String>,
) -> Result<T, String> {
    let authority = reader(home, user)?;
    if authority.user.acl_generation != user.acl_generation {
        return Err("member thread authority changed".into());
    }
    let mut conn = store::open(sessions).await?;
    authority.recheck(home)?;
    let deadline = std::time::Instant::now() + duduclaw_auth::ACL_DELIVERY_WAIT;
    let result = users.with_acl_generation(user.acl_generation, || {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() { return Err("member thread authority changed".into()); }
        conn.busy_timeout(duduclaw_auth::busy_timeout_at_least(remaining)).map_err(|e| e.to_string())?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
        if !configured(home) { return Err("member threads disabled".into()); }
        let threads = match selection {
            Selection::Open(agent) => vec![ensure_thread(&tx, &user.user_id, agent, &chrono::Utc::now().to_rfc3339())?],
            Selection::History(id) => {
                // IDs are lookup keys, never ownership proofs. Admin has no exception.
                let agent: Option<String> = tx.query_row(
                    "SELECT agent_id FROM member_threads WHERE id=?1 AND user_id=?2",
                    params![id, user.user_id], |r| r.get(0)).optional().map_err(|e| e.to_string())?;
                vec![store::thread(&tx, &user.user_id, &agent.ok_or("thread not found")?)
                    .map_err(|e| e.to_string())?.ok_or("thread not found")?]
            }
            Selection::List => {
                let mut stmt = tx.prepare("SELECT agent_id FROM member_threads WHERE user_id=?1 ORDER BY id")
                    .map_err(|e| e.to_string())?;
                let agents = stmt.query_map([&user.user_id], |r| r.get::<_, String>(0))
                    .map_err(|e| e.to_string())?.collect::<rusqlite::Result<Vec<_>>>().map_err(|e| e.to_string())?;
                agents.into_iter().map(|agent| store::thread(&tx, &user.user_id, &agent)
                    .map_err(|e| e.to_string())?.ok_or("thread not found".into()))
                    .collect::<Result<Vec<_>, String>>()?
            }
        };
        let mut snapshots = Vec::new();
        for thread in threads {
            if !link::anchor_owned(&tx, &thread)? { return Err("thread not found".into()); }
            let mut links = Vec::new();
            for mut entry in store::links(&tx, &thread.id).map_err(|e| e.to_string())? {
                if link::valid(&tx, &authority, &thread, &entry)? {
                    entry.last_verified_at = chrono::Utc::now().to_rfc3339();
                    tx.execute("UPDATE member_thread_links SET last_verified_at=?2 WHERE session_id=?1",
                        params![entry.session_id, entry.last_verified_at]).map_err(|e| e.to_string())?;
                    links.push(entry);
                } else {
                    store::unlink(&tx, &entry.session_id).map_err(|e| e.to_string())?;
                }
            }
            snapshots.push(ThreadSnapshot { thread, links });
        }
        let result = project(&tx, snapshots)?;
        if !configured(home) { return Err("member threads disabled".into()); }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(result)
    }).map_err(|_| "member thread authority changed".to_owned());
    conn.busy_timeout(std::time::Duration::from_secs(5)).map_err(|e| e.to_string())?;
    result?
}
