//! SELECT-only source for restricted readers. Scope precedes list limits;
//! private titles, hidden turns, tool payloads and summaries are not loaded.
use super::{Class, classify};
use crate::session::SessionMessage;
use crate::session_origin::{OriginKind, SessionOrigin};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::path::Path;
pub const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_ROWS: usize = 20_000;
const MAX_SESSIONS: usize = 10_000;
pub struct Metadata {
    pub id: String,
    pub agent: String,
    pub class: Class,
    pub title: Option<String>,
    pub last_active: String,
}
pub struct StoredRow {
    pub id: i64,
    pub notice_kind: Option<String>,
    pub message: SessionMessage,
}
/// Admission is acquired before spawn_blocking and held by the closure.
/// Abandoned requests cannot grow an unbounded SQLite worker queue.
pub fn permit() -> Result<tokio::sync::OwnedSemaphorePermit, String> {
    static READERS: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> =
        std::sync::OnceLock::new();
    READERS
        .get_or_init(|| std::sync::Arc::new(tokio::sync::Semaphore::new(4)))
        .clone()
        .try_acquire_owned()
        .map_err(|_| "history busy".into())
}
pub fn open(home: &Path) -> Result<Connection, String> {
    let c = Connection::open_with_flags(
        home.join("sessions.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|_| "history unavailable")?;
    c.busy_timeout(std::time::Duration::from_secs(3))
        .map_err(|_| "history unavailable")?;
    Ok(c)
}
fn time(raw: &str) -> Result<String, String> {
    chrono::DateTime::parse_from_rfc3339(raw)
        .map(|t| t.with_timezone(&chrono::Utc).to_rfc3339())
        .or_else(|_| {
            chrono::NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S")
                .map(|t| t.and_utc().to_rfc3339())
        })
        .map_err(|_| "history unavailable".into())
}
fn meta(row: &rusqlite::Row<'_>, user: &str) -> rusqlite::Result<Metadata> {
    let id: String = row.get(0)?;
    let kind: Option<String> = row.get(2)?;
    let owner: Option<String> = row.get(3)?;
    let origin = kind.map(|k| match (OriginKind::parse(&k), owner) {
        (OriginKind::WebchatUser, Some(owner)) => SessionOrigin::webchat_user(&owner),
        (kind, _) => SessionOrigin::of_kind(kind),
    });
    Ok(Metadata {
        id: id.clone(),
        agent: row.get(1)?,
        class: classify(&id, origin.as_ref(), user),
        title: row.get(4)?,
        last_active: row.get(5)?,
    })
}
/// RM-173: in the restricted reader, a conversation that SOMEONE ELSE
/// cleared (`archive_reason = 'user'`, or the sticky `user_cleared_at` that
/// survives an Admin restore — e.g. a messaging-app customer's `/new`) reads
/// as missing, archived or restored; the viewer's own cleared WebChat stays
/// visible (and restorable) to them. `?2` is the viewer.
const NOT_SOMEONE_ELSES_CLEAR: &str = " AND NOT ((archive_reason IS 'user' OR user_cleared_at IS NOT NULL) AND NOT (origin_kind IS 'webchat_user' AND owner_user_id IS ?2))";
pub fn metadata(c: &Connection, user: &str, id: &str) -> Result<Option<Metadata>, String> {
    metadata_in(c, user, id, false)
}
/// RM-173: [`metadata`] of a live (`archived = false`) or an archived
/// (`archived = true`) conversation; the other state reads as missing.
pub fn metadata_in(c: &Connection, user: &str, id: &str, archived: bool) -> Result<Option<Metadata>, String> {
    let sql = format!("SELECT id,agent_id,origin_kind,owner_user_id,CASE WHEN origin_kind='webchat_user' AND owner_user_id=?2 THEN title ELSE NULL END,last_active FROM sessions WHERE id=?1 AND (archived_at IS NOT NULL)=?3{NOT_SOMEONE_ELSES_CLEAR}");
    let m=c.query_row(&sql,params![id,user,archived],|r|meta(r,user)).optional().map_err(|_|"history unavailable")?;
    m.map(|mut m| {
        if m.class != Class::Hidden {
            m.last_active = time(&m.last_active)?;
        }
        Ok(m)
    })
    .transpose()
}
pub fn list(
    c: &Connection,
    user: &str,
    agent: &str,
    limit: usize,
) -> Result<Vec<Metadata>, String> {
    list_in(c, user, agent, limit, false)
}
/// RM-173: [`list`] over live (`archived = false`) or only archived
/// (`archived = true`) conversations, with the same origin scope.
pub fn list_in(
    c: &Connection,
    user: &str,
    agent: &str,
    limit: usize,
    archived: bool,
) -> Result<Vec<Metadata>, String> {
    list_in_scoped(c, user, agent, limit, archived, false)
}

/// Apply the credential scope before the row cap and caller's list limit.
pub fn list_in_for_reader(
    c: &Connection,
    ctx: &duduclaw_auth::UserContext,
    agent: &str,
    limit: usize,
    archived: bool,
) -> Result<Vec<Metadata>, String> {
    list_in_scoped(c, &ctx.user_id, agent, limit, archived, ctx.member_key_id.is_some())
}

fn list_in_scoped(
    c: &Connection,
    user: &str,
    agent: &str,
    limit: usize,
    archived: bool,
    own_only: bool,
) -> Result<Vec<Metadata>, String> {
    if !(1..=MAX_SESSIONS).contains(&limit) {
        return Err("invalid limit".into());
    }
    let sql = format!("SELECT id,agent_id,origin_kind,owner_user_id,CASE WHEN origin_kind='webchat_user' AND owner_user_id=?2 THEN title ELSE NULL END,last_active FROM sessions WHERE agent_id=?1 AND (archived_at IS NOT NULL)=?4{NOT_SOMEONE_ELSES_CLEAR} AND ((origin_kind='webchat_user' AND owner_user_id=?2) OR origin_kind IN ('channel','webchat_visitor','public_visitor')) AND (?5=0 OR (origin_kind='webchat_user' AND owner_user_id=?2)) ORDER BY last_active DESC,id DESC LIMIT ?3");
    let mut s=c.prepare(&sql).map_err(|_|"history unavailable")?;
    let entries = s
        .query_map(params![agent, user, (MAX_SESSIONS + 1) as i64, archived, own_only], |r| {
            meta(r, user)
        })
        .map_err(|_| "history unavailable")?;
    let mut out = Vec::new();
    for (i, m) in entries.enumerate() {
        if i == MAX_SESSIONS {
            return Err("history unavailable".into());
        }
        let mut m = m.map_err(|_| "history unavailable")?;
        if m.class == Class::Hidden {
            continue;
        }
        m.last_active = time(&m.last_active)?;
        out.push(m);
        if out.len() == limit {
            break;
        }
    }
    Ok(out)
}
pub fn rows(c: &Connection, id: &str) -> Result<Vec<StoredRow>, String> {
    read_rows(c, id, false, None)
}
/// Only the conversation display includes failure notices. Runs, search and
/// portable exports must keep using `rows`.
pub fn conversation_rows(c: &Connection, id: &str) -> Result<Vec<StoredRow>, String> {
    read_rows(c, id, true, None)
}

/// Compare instants inside SQLite, before content loading and row/byte caps.
/// SQLite's date functions round fractional seconds; bindings have microsecond
/// precision. Invalid/NULL timestamps fail the query rather than bypassing it.
fn install_cutoff(c: &Connection) -> Result<(), String> {
    use rusqlite::functions::FunctionFlags;
    c.create_scalar_function("history_at_or_after", 2,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC, |ctx| {
            let parse = |raw: String| -> rusqlite::Result<chrono::DateTime<chrono::FixedOffset>> {
                let normalized = time(&raw).map_err(|error| rusqlite::Error::UserFunctionError(
                    Box::new(std::io::Error::other(error))))?;
                chrono::DateTime::parse_from_rfc3339(&normalized)
                    .map_err(|error| rusqlite::Error::UserFunctionError(Box::new(error)))
            };
            Ok(parse(ctx.get::<String>(0)?)? >= parse(ctx.get::<String>(1)?)?)
        }).map_err(|_| "history unavailable".into())
}

/// Opt-in upgrade for the conversation RPCs only. Search, runs, exports and
/// manager views retain their original classification and title policy.
pub fn upgrade_own_channel(
    c: &Connection,
    metadata: &mut Metadata,
    channels: &super::own_channel::OwnChannels,
) -> Result<(), String> {
    if !matches!(metadata.class, Class::External { .. }) { return Ok(()); }
    let kind: Option<String> = c.query_row("SELECT origin_kind FROM sessions WHERE id=?1",
        [&metadata.id], |r| r.get(0)).map_err(|_| "history unavailable")?;
    let origin = kind.map(|kind| SessionOrigin::of_kind(OriginKind::parse(&kind)));
    let class = channels.classify(&metadata.id, origin.as_ref());
    if let Class::OwnChannel { since, .. } = &class {
        install_cutoff(c)?;
        // Include hidden/undone/tool rows: any pre-binding material could have
        // contributed to the stored title. Never load that title in this case.
        metadata.title = c.query_row(
            "SELECT CASE WHEN EXISTS (SELECT 1 FROM session_messages WHERE session_id=?1 AND NOT history_at_or_after(timestamp,?2)) THEN NULL ELSE title END FROM sessions WHERE id=?1",
            params![metadata.id, since], |r| r.get(0)).map_err(|_| "history unavailable")?;
        metadata.class = class;
    }
    Ok(())
}

pub fn conversation_rows_since(c: &Connection, id: &str, since: &str) -> Result<Vec<StoredRow>, String> {
    time(since)?;
    install_cutoff(c)?;
    read_rows(c, id, true, Some(since))
}

pub fn conversation_turns(c: &Connection, id: &str, since: Option<&str>) -> Result<i64, String> {
    let cutoff = if let Some(since) = since {
        time(since)?;
        install_cutoff(c)?;
        " AND history_at_or_after(timestamp,?2)"
    } else { " AND ?2 IS NULL" };
    c.query_row(&format!("SELECT COUNT(*) FROM session_messages WHERE session_id=?1 AND (hidden=0 OR notice_kind='turn_failure') AND undone_at IS NULL AND role IN ('user','assistant'){cutoff}"),
        params![id, since], |r| r.get(0)).map_err(|_| "history unavailable".into())
}

fn read_rows(c: &Connection, id: &str, notices: bool, since: Option<&str>) -> Result<Vec<StoredRow>, String> {
    // Non-display readers retain the original schema requirements: they never
    // need the notice column to read visible conversation rows.
    let notice_column = if notices { "notice_kind" } else { "NULL" };
    let cutoff = if since.is_some() { " AND history_at_or_after(timestamp,?5)" } else { " AND ?5 IS NULL" };
    let sql = format!("SELECT id,role,CASE WHEN length(CAST(content AS BLOB))<=?2 THEN content ELSE NULL END,tokens,timestamp,{notice_column} FROM session_messages WHERE session_id=?1 AND (hidden=0 OR (?4 AND {notice_column}='turn_failure')) AND undone_at IS NULL AND role IN ('user','assistant'){cutoff} ORDER BY id LIMIT ?3");
    let mut s=c.prepare(&sql).map_err(|_|"history unavailable")?;
    let entries = s
        .query_map(params![id, MAX_BYTES as i64, (MAX_ROWS + 1) as i64, notices, since], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, u32>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
            ))
        })
        .map_err(|_| "history unavailable")?;
    let mut out = Vec::new();
    let mut bytes = 0usize;
    for (i, row) in entries.enumerate() {
        if i == MAX_ROWS {
            return Err("history unavailable".into());
        }
        let (id, role, body, tokens, stamp, notice_kind) = row.map_err(|_| "history unavailable")?;
        let content = body.ok_or("history unavailable")?;
        bytes = bytes.saturating_add(content.len());
        if bytes > MAX_BYTES {
            return Err("history unavailable".into());
        }
        out.push(StoredRow {
            id,
            notice_kind: notice_kind.clone(),
            message: SessionMessage {
                trusted_notice: false,
                role,
                content: crate::session_notice::display_text(&content, notice_kind.as_deref()),
                tokens,
                timestamp: time(&stamp)?,
            },
        });
    }
    Ok(out)
}
#[cfg(test)]
#[path = "read_tests.rs"]
mod tests;
