//! Prompt-only reads. Keep authorization and transcript reads in one session
//! snapshot, then recheck live binding authority after the caller's projection.
use super::*;
use rusqlite::OptionalExtension;

pub(crate) struct ContextRow {
    pub id: i64,
    pub session: String,
    pub channel: String,
    pub at: String,
    pub role: String,
    pub content: String,
    pub trusted_notice: bool,
}

/// The stored link is only a lookup hint. Both the asking surface and every
/// source must still be owned by the authenticated member and the same agent.
pub(crate) async fn with_context<T>(home: &Path, sessions: &SessionManager,
    session: &str, agent: &str, sender: &str,
    project: impl FnOnce(Vec<ContextRow>) -> Result<T, String>,
) -> Result<Option<T>, String> {
    if !configured(home) { return Ok(None); }
    let mut conn = store::open(sessions).await?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
    let owner: Option<String> = tx.query_row(
        "SELECT t.user_id FROM member_threads t WHERE t.agent_id=?2 AND
         (t.anchor_session=?1 OR EXISTS(SELECT 1 FROM member_thread_links l
          WHERE l.thread_id=t.id AND l.session_id=?1))",
        params![session, agent], |r| r.get(0)).optional().map_err(|e| e.to_string())?;
    let Some(owner) = owner else { return Ok(None); };
    let thread = store::thread(&tx, &owner, agent).map_err(|e| e.to_string())?.ok_or("thread unavailable")?;
    let authority = if session == thread.anchor_session {
        let principal = crate::ccr_runtime::AUTHENTICATED_WEBCHAT_PRINCIPAL.try_with(Clone::clone).ok();
        if principal.as_deref() != Some(owner.as_str()) { return Ok(None); }
        link::Authority::load(home, &owner)?
    } else {
        let channel = session.split_once(':').map(|(channel, _)| channel).unwrap_or("");
        let Some(authority) = link::Authority::sender(home, channel, sender)? else { return Ok(None); };
        if authority.user.user_id != owner { return Ok(None); }
        authority
    };
    if !link::anchor_owned(&tx, &thread)? { return Ok(None); }
    let mut sources = Vec::new();
    let mut current_valid = session == thread.anchor_session;
    for entry in store::links(&tx, &thread.id).map_err(|e| e.to_string())? {
        if !link::valid(&tx, &authority, &thread, &entry)? { continue; }
        if entry.session_id == session { current_valid = true; }
        else { sources.push((entry.session_id, entry.channel, entry.since)); }
    }
    if !current_valid { return Ok(None); }
    if session != thread.anchor_session {
        sources.push((thread.anchor_session, "webchat".into(), thread.created_at));
    }
    let mut rows = Vec::new();
    for (source, channel, since) in sources {
        let cutoff = chrono::DateTime::parse_from_rfc3339(&since).map_err(|_| "invalid thread cutoff")?;
        let mut stmt = tx.prepare("SELECT id,role,content,timestamp,notice_kind FROM session_messages
            WHERE session_id=?1 AND hidden=0 AND undone_at IS NULL
            AND role IN ('user','assistant') AND julianday(timestamp)>=julianday(?2)
            ORDER BY id").map_err(|e| e.to_string())?;
        let messages = stmt.query_map(params![source, since], |r| {
            let role: String = r.get(1)?;
            let kind: Option<String> = r.get(4)?;
            Ok(ContextRow { id: r.get(0)?, session: source.clone(), channel: channel.clone(),
                trusted_notice: crate::session_notice::trusted_row(&role, kind.as_deref()),
                role, content: r.get(2)?, at: r.get(3)? })
        }).map_err(|e| e.to_string())?;
        for row in messages {
            let row = row.map_err(|e| e.to_string())?;
            // SQLite's date precision is milliseconds; the binding epoch can
            // be microseconds. Never admit a row rounded across the boundary.
            if chrono::DateTime::parse_from_rfc3339(&row.at).map_err(|_| "invalid thread timestamp")? >= cutoff {
                rows.push(row);
            }
        }
    }
    let result = project(rows)?;
    authority.recheck(home)?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(Some(result))
}
