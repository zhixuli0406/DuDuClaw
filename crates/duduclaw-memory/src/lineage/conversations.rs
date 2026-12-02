//! Read-only conversation-derived facts. The host supplies freshly authorized
//! (employee, session, cutoff) tuples; no client-provided session list is trusted.
use chrono::{DateTime, Utc};
use duduclaw_core::{DuDuClawError, Result};
use rusqlite::{Connection, OpenFlags, functions::FunctionFlags, params};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub const MAX_CONVERSATION_SOURCES: usize = 10_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConversationSource {
    pub agent_id: String,
    pub session: String,
    pub channel: String,
    pub since: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationCursor {
    pub observed_micros: i64,
    pub store: String,
    pub id: String,
}

#[derive(Debug)]
pub struct ConversationFact {
    pub cursor: ConversationCursor,
    pub content: String,
    pub agent_id: String,
    pub channel: String,
    pub observed_at: String,
}

fn error(e: impl std::fmt::Display) -> DuDuClawError {
    DuDuClawError::Memory(format!("conversation facts: {e}"))
}

/// Opens an existing database read-only: no migrations, access-count writes,
/// temporary tables or engine initialization. All scope and version filters
/// precede pagination in SQL. Mixed/unknown lineage is refused as a whole:
/// one allowed origin must never launder content from another person's turn.
pub fn list_current(
    path: &Path,
    sources: &[ConversationSource],
    before: Option<&ConversationCursor>,
    limit: usize,
) -> Result<Vec<ConversationFact>> {
    if sources.len() > MAX_CONVERSATION_SOURCES || !(1..=51).contains(&limit) {
        return Err(error("invalid query bounds"));
    }
    for source in sources {
        if source.agent_id.is_empty() || source.session.is_empty() || source.channel.is_empty()
            || DateTime::parse_from_rfc3339(&source.since).is_err()
        {
            return Err(error("invalid source authority"));
        }
    }
    if sources.is_empty() { return Ok(Vec::new()); }
    let conn = Connection::open_with_flags(path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX).map_err(error)?;
    conn.busy_timeout(std::time::Duration::from_secs(3)).map_err(error)?;
    // Preserve microseconds and time zone offsets; SQLite date functions round.
    conn.create_scalar_function("conversation_micros", 1,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC, |ctx| {
            Ok(ctx.get::<Option<String>>(0)?.and_then(|raw|
                DateTime::parse_from_rfc3339(&raw).ok().map(|t| t.timestamp_micros())))
        }).map_err(error)?;
    let sources = serde_json::to_string(sources).map_err(error)?;
    let mut stmt = conn.prepare(
        "WITH allowed AS MATERIALIZED (
            SELECT json_extract(value,'$.agent_id') AS agent,
                   json_extract(value,'$.session') AS session,
                   json_extract(value,'$.channel') AS channel,
                   conversation_micros(json_extract(value,'$.since')) AS since
            FROM json_each(?1)
         ), eligible AS (
            SELECT o.memory_store AS store, o.memory_id AS id, o.agent_id AS agent,
                   MIN(a.channel) AS channel,
                   MAX(conversation_micros(o.source_observed_at)) AS observed
            FROM allowed a JOIN memory_origins o INDEXED BY idx_origins_source
              ON o.agent_id=a.agent AND o.source_session=a.session
             AND conversation_micros(o.source_observed_at)>=a.since
            WHERE NOT EXISTS (
                SELECT 1 FROM memory_origins x
                WHERE x.memory_store=o.memory_store AND x.memory_id=o.memory_id
                  AND NOT EXISTS (SELECT 1 FROM allowed b
                    WHERE b.agent=x.agent_id AND b.session=x.source_session
                      AND conversation_micros(x.source_observed_at)>=b.since))
            GROUP BY o.memory_store,o.memory_id,o.agent_id
         ), facts AS (
            SELECT e.*,m.content FROM eligible e JOIN memories m
              ON e.store='memories' AND m.id=e.id AND m.agent_id=e.agent
            WHERE m.quarantined=0 AND m.superseded_by IS NULL
              AND conversation_micros(COALESCE(m.valid_from,m.timestamp))<=?2
              AND (m.valid_until IS NULL OR conversation_micros(m.valid_until)>?2)
            UNION ALL
            SELECT e.*,k.fact AS content FROM eligible e JOIN key_facts k
              ON e.store='key_facts' AND k.id=e.id AND k.agent_id=e.agent
         )
         SELECT store,id,agent,channel,observed,content FROM facts
         WHERE ?3 IS NULL OR (observed,store,id)<(?3,?4,?5)
         ORDER BY observed DESC,store DESC,id DESC LIMIT ?6"
    ).map_err(error)?;
    let rows = stmt.query_map(params![sources, Utc::now().timestamp_micros(),
        before.map(|c| c.observed_micros), before.map(|c| c.store.as_str()),
        before.map(|c| c.id.as_str()), limit as i64], |r| {
        let observed_micros: i64 = r.get(4)?;
        Ok((ConversationCursor { observed_micros, store: r.get(0)?, id: r.get(1)? },
            r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(5)?))
    }).map_err(error)?;
    let mut out = Vec::new();
    for row in rows {
        let (cursor, agent_id, channel, content) = row.map_err(error)?;
        let observed = DateTime::from_timestamp_micros(cursor.observed_micros)
            .ok_or_else(|| error("invalid observed time"))?;
        out.push(ConversationFact { cursor, content, agent_id, channel,
            observed_at: super::format_ts(observed) });
    }
    Ok(out)
}

#[cfg(test)]
#[path = "conversations_tests.rs"]
mod tests;
