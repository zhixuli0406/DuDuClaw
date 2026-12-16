//! Durable, recipient-addressed web notifications. This table stores references,
//! never message bodies, channel addresses, external URLs or rendered summaries.
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

pub(crate) const PAGE_SIZE: u32 = 50;

pub(crate) fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS member_notifications (
            sequence INTEGER PRIMARY KEY AUTOINCREMENT,
            id TEXT NOT NULL UNIQUE,
            tenant_id TEXT NOT NULL,
            producer_kind TEXT NOT NULL CHECK (producer_kind <> ''),
            producer_id TEXT NOT NULL,
            event_key TEXT NOT NULL,
            recipient_id TEXT NOT NULL,
            department TEXT,
            source_kind TEXT NOT NULL,
            source_agent TEXT NOT NULL,
            source_id TEXT NOT NULL,
            source_generation TEXT NOT NULL,
            written_at TEXT NOT NULL,
            delivered_at TEXT,
            read_at TEXT,
            first_read_at TEXT,
            canceled_at TEXT,
            UNIQUE (tenant_id, producer_kind, producer_id, event_key)
        );
        CREATE INDEX IF NOT EXISTS member_notifications_recipient
            ON member_notifications (tenant_id, recipient_id, department, sequence DESC)
            WHERE canceled_at IS NULL;",
    )
}

#[derive(Serialize)]
pub(crate) struct Receipt {
    pub id: String,
    pub written_at: String,
    pub delivered_at: Option<String>,
    pub canceled_at: Option<String>,
    pub duplicate: bool,
}

#[derive(Serialize)]
pub(crate) struct Item {
    pub id: String,
    pub kind: &'static str,
    pub written_at: String,
    pub delivered_at: String,
    pub read_at: Option<String>,
}

pub(crate) struct Source {
    pub agent: String,
    pub id: String,
    pub generation: String,
}

pub(crate) struct Target<'a> {
    pub tenant: &'a str,
    pub recipient: &'a str,
    pub department: Option<&'a str>,
}

pub(crate) struct Row {
    id: String,
    kind: String,
    pub source: Source,
    written_at: String,
    delivered_at: Option<String>,
    read_at: Option<String>,
}

impl Row {
    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            kind: row.get(1)?,
            source: Source {
                agent: row.get(2)?,
                id: row.get(3)?,
                generation: row.get(4)?,
            },
            written_at: row.get(5)?,
            delivered_at: row.get(6)?,
            read_at: row.get(7)?,
        })
    }

    pub fn is_webchat_session(&self) -> bool {
        self.kind == "webchat_session"
    }

    /// First authorized Inbox projection, independent of reads or any future
    /// device delivery. The caller must hold the current source and ACL fence.
    pub fn deliver(
        mut self,
        conn: &Connection,
        target: &Target<'_>,
        now: &str,
        mark_read: Option<bool>,
    ) -> rusqlite::Result<Item> {
        if self.delivered_at.is_none() || mark_read.is_some() {
            if let Some(read) = mark_read {
                self.read_at = if read {
                    self.read_at.or_else(|| Some(now.into()))
                } else {
                    None
                };
            }
            let updated = conn.execute(
                "UPDATE member_notifications SET
                    delivered_at=COALESCE(delivered_at, ?2),
                    read_at=?3, first_read_at=COALESCE(first_read_at, ?3)
                 WHERE id=?1 AND tenant_id=?4 AND recipient_id=?5 AND department IS ?6
                   AND canceled_at IS NULL",
                params![
                    self.id,
                    now,
                    self.read_at,
                    target.tenant,
                    target.recipient,
                    target.department
                ],
            )?;
            if updated == 0 {
                return Err(rusqlite::Error::QueryReturnedNoRows);
            }
        }
        Ok(Item {
            id: self.id,
            kind: "webchat_session",
            written_at: self.written_at,
            delivered_at: self.delivered_at.unwrap_or_else(|| now.into()),
            read_at: self.read_at,
        })
    }
}

pub(crate) fn list(
    conn: &Connection,
    target: &Target<'_>,
    before: Option<&str>,
    include: Option<&str>,
) -> rusqlite::Result<(Vec<Row>, Option<String>)> {
    let mut stmt = conn.prepare(
        "SELECT id,source_kind,source_agent,source_id,source_generation,written_at,delivered_at,read_at
         FROM member_notifications
         WHERE tenant_id=?1 AND recipient_id=?2 AND department IS ?3 AND canceled_at IS NULL
           AND (?4 IS NULL OR sequence < (
               SELECT sequence FROM member_notifications
               WHERE id=?4 AND tenant_id=?1 AND recipient_id=?2 AND department IS ?3
           ))
         ORDER BY sequence DESC LIMIT ?5",
    )?;
    let mut rows = stmt
        .query_map(
            params![
                target.tenant,
                target.recipient,
                target.department,
                before,
                PAGE_SIZE + 1
            ],
            Row::read,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let next = if rows.len() > PAGE_SIZE as usize {
        rows.pop();
        rows.last().map(|row| row.id.clone())
    } else {
        None
    };
    if let Some(id) = include.filter(|id| !rows.iter().any(|row| row.id == *id)) {
        if let Some(row) = get(conn, target, id)? {
            rows.push(row);
        }
    }
    Ok((rows, next))
}

pub(crate) fn get(
    conn: &Connection,
    target: &Target<'_>,
    id: &str,
) -> rusqlite::Result<Option<Row>> {
    conn.query_row(
        "SELECT id,source_kind,source_agent,source_id,source_generation,written_at,delivered_at,read_at
         FROM member_notifications
         WHERE tenant_id=?1 AND recipient_id=?2 AND department IS ?3 AND id=?4 AND canceled_at IS NULL",
        params![target.tenant, target.recipient, target.department, id], Row::read,
    ).optional()
}

pub(crate) fn previous_source(
    conn: &Connection,
    target: &Target<'_>,
    admin: &str,
    key: &str,
    agent: &str,
) -> rusqlite::Result<Option<Source>> {
    conn.query_row(
        "SELECT source_id,source_generation FROM member_notifications
         WHERE tenant_id=?1 AND producer_kind='dashboard_admin' AND producer_id=?2 AND event_key=?3
           AND recipient_id=?4 AND department IS ?5 AND source_kind='webchat_session' AND source_agent=?6",
        params![target.tenant, admin, key, target.recipient, target.department, agent],
        |r| Ok(Source { agent: agent.into(), id: r.get(0)?, generation: r.get(1)? }),
    ).optional()
}

/// Idempotency is producer-scoped and survives cancellation. A key can replay
/// only the original recipient and exact source incarnation.
pub(crate) fn send(
    conn: &Connection,
    target: &Target<'_>,
    admin: &str,
    key: &str,
    source: &Source,
    now: &str,
) -> rusqlite::Result<Option<Receipt>> {
    let id = uuid::Uuid::new_v4().to_string();
    let duplicate = conn.execute(
        "INSERT INTO member_notifications
            (id,tenant_id,producer_kind,producer_id,event_key,recipient_id,department,
             source_kind,source_agent,source_id,source_generation,written_at)
         VALUES (?1,?2,'dashboard_admin',?3,?4,?5,?6,'webchat_session',?7,?8,?9,?10)
         ON CONFLICT (tenant_id,producer_kind,producer_id,event_key) DO NOTHING",
        params![
            id,
            target.tenant,
            admin,
            key,
            target.recipient,
            target.department,
            source.agent,
            source.id,
            source.generation,
            now
        ],
    )? == 0;
    conn.query_row(
        "SELECT id,written_at,delivered_at,canceled_at FROM member_notifications
         WHERE tenant_id=?1 AND producer_kind='dashboard_admin' AND producer_id=?2 AND event_key=?3
           AND recipient_id=?4 AND department IS ?5 AND source_kind='webchat_session'
           AND source_agent=?6 AND source_id=?7 AND source_generation=?8",
        params![
            target.tenant,
            admin,
            key,
            target.recipient,
            target.department,
            source.agent,
            source.id,
            source.generation
        ],
        |r| {
            Ok(Receipt {
                id: r.get(0)?,
                written_at: r.get(1)?,
                delivered_at: r.get(2)?,
                canceled_at: r.get(3)?,
                duplicate,
            })
        },
    )
    .optional()
}

pub(crate) fn cancel(
    conn: &Connection,
    tenant: &str,
    admin: &str,
    id: &str,
    now: &str,
) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "UPDATE member_notifications SET canceled_at=COALESCE(canceled_at, ?4)
         WHERE tenant_id=?1 AND producer_kind='dashboard_admin' AND producer_id=?2 AND id=?3
         RETURNING canceled_at",
        params![tenant, admin, id, now],
        |r| r.get(0),
    )
    .optional()
}
