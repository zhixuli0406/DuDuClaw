//! Transactional approval decision receipts consumed only by the gateway's rules engine.

use super::{
    ApprovalBroker, ApprovalId, ApprovalRecord, ApprovalStatus, RequestKind, begin_live_write,
    commit_live_write, verify_live_io,
};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;

pub const CREATED: &str = "approval_created";
pub const RESOLVED: &str = "approval_resolved";

pub(crate) fn is_trigger(name: &str) -> bool {
    matches!(name, CREATED | RESOLVED)
}

#[derive(Debug, Clone)]
pub struct RuleEvent {
    generation: String,
    outcome: Outcome,
    pub(crate) approval_id: String,
    pub(crate) agent_id: String,
    occurred_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy)]
enum Outcome {
    Created,
    Approved,
    Denied,
    Expired,
    Cancelled,
}

impl Outcome {
    fn parse(phase: &str, status: &str) -> Option<Self> {
        Some(match (phase, status) {
            ("created", "pending") => Self::Created,
            ("resolved", "approved") => Self::Approved,
            ("resolved", "denied") => Self::Denied,
            ("resolved", "expired") => Self::Expired,
            ("resolved", "cancelled") => Self::Cancelled,
            _ => return None,
        })
    }

    fn phase(self) -> &'static str {
        match self { Self::Created => "created", _ => "resolved" }
    }

    fn name(self) -> &'static str {
        match self { Self::Created => CREATED, _ => RESOLVED }
    }

    fn status(self) -> &'static str {
        match self {
            Self::Created => "pending",
            Self::Approved => "approved",
            Self::Denied => "denied",
            Self::Expired => "expired",
            Self::Cancelled => "cancelled",
        }
    }
}

fn valid_uuid(id: &str) -> bool {
    uuid::Uuid::parse_str(id).is_ok_and(|parsed| parsed.to_string() == id)
}

impl RuleEvent {
    pub(crate) fn name(&self) -> &'static str {
        self.outcome.name()
    }

    pub(crate) fn event_id(&self) -> String {
        format!("{}:{}", self.generation, self.outcome.phase())
    }

    pub(crate) fn occurred_at(&self) -> DateTime<Utc> {
        self.occurred_at
    }

    pub(crate) fn status(&self) -> &'static str {
        self.outcome.status()
    }
}

const PREVIEW_SCHEMA: &str = include_str!("../../../duduclaw-import/src/approvals-lifecycle-v189.sql");
const AUTHORITY_SCHEMA: &str = include_str!("../../../duduclaw-import/src/approvals-lifecycle-authority-v189.sql");
const STRICT_SCHEMA: &str = include_str!("../../../duduclaw-import/src/approvals-lifecycle-strict-v189.sql");

type SchemaObject = (String, String, String, Option<String>);

fn lifecycle_schema(conn: &Connection) -> rusqlite::Result<Vec<SchemaObject>> {
    let mut stmt = conn.prepare(
        "SELECT type,name,tbl_name,sql FROM main.sqlite_schema
         WHERE name COLLATE NOCASE IN ('approval_current_turn_origins','approval_authorized_turn_origins','approval_rule_event_resolved')
            OR tbl_name COLLATE NOCASE IN ('approval_rule_events','approval_rule_receipts','approval_rule_turn_origins')
         ORDER BY name",
    )?;
    let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?;
    rows.collect()
}

pub(super) fn install_schema(tx: &rusqlite::Transaction<'_>) -> Result<(), String> {
    let actual = lifecycle_schema(tx).map_err(|e| e.to_string())?;
    let has = |name: &str| actual.iter().any(|entry| entry.1 == name);
    let preview = has("approval_rule_events");
    let authority = has("approval_rule_receipts");
    let strict = has("approval_authorized_turn_origins");
    let generation: Option<bool> = tx.query_row(
        "SELECT type='TEXT' AND \"notnull\"=0 AND dflt_value IS NULL AND pk=0 AND hidden=0
         FROM pragma_table_xinfo('approvals','main') WHERE name='lifecycle_generation' COLLATE NOCASE",
        [], |row| row.get(0),
    ).optional().map_err(|e| e.to_string())?;

    // Let SQLite normalize the reviewed DDL when it records the definition.
    // The view name alone cannot certify a completed migration or its tables.
    let expected = Connection::open_in_memory().map_err(|e| e.to_string())?;
    expected.execute_batch("CREATE TABLE approvals (id TEXT);").map_err(|e| e.to_string())?;
    for sql in [
        preview.then_some(PREVIEW_SCHEMA),
        authority.then_some(AUTHORITY_SCHEMA),
        strict.then_some(STRICT_SCHEMA),
    ].into_iter().flatten() {
        expected.execute_batch(sql).map_err(|e| e.to_string())?;
    }
    if (strict && !authority)
        || generation != (preview || authority).then_some(true)
        || actual != lifecycle_schema(&expected).map_err(|e| e.to_string())?
    {
        return Err("unrecognized approval lifecycle authority schema".into());
    }
    if !strict {
        if generation.is_none() {
            tx.execute("ALTER TABLE approvals ADD COLUMN lifecycle_generation TEXT", [])
                .map_err(|e| e.to_string())?;
        }
        tx.execute_batch(AUTHORITY_SCHEMA).map_err(|e| e.to_string())?;
        if preview {
            // Only the retained broker creation proves preview provenance.
            // Preview resolution came from a general status trigger.
            tx.execute(
                "UPDATE approvals SET lifecycle_generation=NULL
                 WHERE lifecycle_generation IS NOT NULL
                   AND EXISTS (SELECT 1 FROM approval_rule_events p WHERE p.generation=approvals.lifecycle_generation
                               AND p.approval_id=approvals.id AND p.agent_id=approvals.agent_id
                               AND p.phase='created' AND p.status='pending')
                   AND NOT EXISTS (SELECT 1 FROM approval_rule_receipts r WHERE r.generation=approvals.lifecycle_generation)",
                [],
            ).map_err(|e| e.to_string())?;
        }
        tx.execute_batch(STRICT_SCHEMA).map_err(|e| e.to_string())?;
    }
    tx.prepare("SELECT approval_id, session_id, turn_id FROM main.approval_authorized_turn_origins LIMIT 0")
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub(super) fn record_creation(conn: &Connection, record: &ApprovalRecord) -> Result<(), String> {
    if record.request_kind != RequestKind::Approval || record.status != ApprovalStatus::Pending
        || record.action_kind == crate::autopilot_approval::ACTION_KIND
        // Unattributed legacy cards retain the existing Admin review path.
        || record.agent_id.is_empty()
    {
        return Ok(());
    }
    if !duduclaw_core::is_valid_agent_id(&record.agent_id) || !valid_uuid(record.id.as_str()) {
        return Err("invalid approval rule receipt identity".into());
    }
    let generation = uuid::Uuid::new_v4().to_string();
    let changed = conn.execute(
        "UPDATE approvals SET lifecycle_generation=?2
         WHERE id=?1 AND lifecycle_generation IS NULL AND agent_id=?3 AND status='pending'",
        params![record.id.as_str(), generation, record.agent_id],
    ).map_err(|e| e.to_string())?;
    if changed != 1 { return Err("approval rule receipt generation not bound".into()); }
    conn.execute(
        "INSERT INTO approval_rule_receipts (generation, approval_id, agent_id, phase, status, occurred_at)
         VALUES (?1, ?2, ?3, 'created', 'pending', ?4)",
        params![generation, record.id.as_str(), record.agent_id, record.created_at],
    ).map_err(|e| e.to_string())?;
    Ok(())
}

/// Bind only an origin accepted by the broker for this generation.
pub(super) fn record_turn_origin(
    conn: &Connection, id: &ApprovalId, session: &str, turn: &str,
) -> Result<(), String> {
    conn.execute(
        "INSERT INTO approval_rule_turn_origins (generation, session_id, turn_id)
         SELECT a.lifecycle_generation, ?2, ?3 FROM approvals a
         JOIN approval_rule_receipts r ON r.generation=a.lifecycle_generation AND r.phase='created'
             AND r.status='pending' AND r.approval_id=a.id AND r.agent_id=a.agent_id
         WHERE a.id=?1 AND NOT EXISTS (
             SELECT 1 FROM cancelled_approval_turns WHERE session_id=?2 AND turn_id=?3)
         ON CONFLICT(generation, session_id, turn_id) DO NOTHING",
        params![id.as_str(), session, turn],
    ).map_err(|e| e.to_string())?;
    Ok(())
}

/// Called only after a successful decision CAS, on the same transaction.
pub(in crate::approval) fn record_resolution(
    tx: &rusqlite::Transaction<'_>, id: &ApprovalId, status: ApprovalStatus,
) -> Result<(), String> {
    match status {
        ApprovalStatus::Approved => resolve(tx, id.as_str(), Outcome::Approved),
        ApprovalStatus::Denied => resolve(tx, id.as_str(), Outcome::Denied),
        ApprovalStatus::Expired => resolve(tx, id.as_str(), Outcome::Expired),
        _ => Ok(()),
    }
}

pub(super) fn record_turn_cancellation(tx: &rusqlite::Transaction<'_>, id: &str) -> Result<(), String> {
    resolve(tx, id, Outcome::Cancelled)
}

fn resolve(tx: &rusqlite::Transaction<'_>, id: &str, outcome: Outcome) -> Result<(), String> {
    let stored_status = match outcome { Outcome::Cancelled => "denied", _ => outcome.status() };
    // The creation receipt acts as the version boundary. Preview, legacy
    // and imported cards never produce a resolution via this path.
    let written = tx.execute(
        "INSERT INTO approval_rule_receipts (generation, approval_id, agent_id, phase, status, occurred_at)
         SELECT a.lifecycle_generation, a.id, a.agent_id, 'resolved', ?2, a.decided_at
         FROM approvals a JOIN approval_rule_receipts c ON c.generation=a.lifecycle_generation
             AND c.phase='created' AND c.status='pending' AND c.approval_id=a.id AND c.agent_id=a.agent_id
         WHERE a.id=?1 AND a.status=?3",
        params![id, outcome.status(), stored_status],
    ).map_err(|e| e.to_string())?;
    if written != 1 {
        let legacy: bool = tx.query_row(
            "SELECT lifecycle_generation IS NULL FROM approvals WHERE id=?1", [id], |row| row.get(0),
        ).map_err(|e| e.to_string())?;
        if !legacy { return Err("approval resolution missing its creation receipt".into()); }
    }
    Ok(())
}

/// Authorization reads the current card of the exact generation, never a
/// replacement that happens to reuse a keyed approval id.
pub(crate) fn live_card(
    home: &Path, event_name: &str, fields: &serde_json::Map<String, serde_json::Value>,
) -> Option<ApprovalRecord> {
    let mut conn = open_existing(home, false).ok()??;
    let tx = conn.transaction().ok()?;
    live_card_in(&tx, home, event_name, fields)
}

/// Keep approval writers behind the exact source check until the queue claim
/// commits. The caller holds the autopilot rule writer fence first.
pub(crate) fn with_dispatch_authority<T>(
    home: &Path, event_name: &str, fields: &serde_json::Map<String, serde_json::Value>,
    claim: impl FnOnce() -> Result<T, String>,
) -> Result<Option<T>, String> {
    let Some(mut conn) = open_existing(home, true)? else { return Ok(None); };
    let tx = begin_live_write(&mut conn)?;
    if live_card_in(&tx, home, event_name, fields).is_none() { return Ok(None); }
    let claimed = claim()?;
    drop(tx);
    Ok(Some(claimed))
}

fn open_existing(home: &Path, writable: bool) -> Result<Option<super::PrivateConnection>, String> {
    use duduclaw_core::private_sqlite::APPROVALS_DB;
    #[cfg(not(windows))]
    {
        use duduclaw_core::private_sqlite::{self, Access};
        let access = if writable { Access::ReadWrite } else { Access::ReadOnly };
        private_sqlite::open(home, APPROVALS_DB, access).map_err(|e| e.to_string())
    }
    #[cfg(windows)]
    {
        use crate::fs_safe::sqlite::{self, Access};
        if !sqlite::private_exists(home, APPROVALS_DB)? { return Ok(None); }
        let access = if writable { Access::ReadWrite } else { Access::ReadOnly };
        let directory = home.join(duduclaw_core::private_sqlite::PRIVATE_DIRECTORY);
        sqlite::open_existing(&directory, APPROVALS_DB, access)
            .map(super::PrivateConnection::Disk).map(Some).map_err(|e| e.to_string())
    }
}

fn live_card_in(
    conn: &Connection, home: &Path, event_name: &str, fields: &serde_json::Map<String, serde_json::Value>,
) -> Option<ApprovalRecord> {
    let field = |name| fields.get(name).and_then(serde_json::Value::as_str);
    let approval_id = field("approval_id")?;
    let event_id = field("event_id")?;
    let agent = field("agent_id")?;
    let (generation, phase) = event_id.split_once(':')?;
    let outcome = Outcome::parse(phase, field("status")?)?;
    if fields.len() != 5 || outcome.name() != event_name || field("event") != Some(event_name)
        || !valid_uuid(generation) || !valid_uuid(approval_id) || !duduclaw_core::is_valid_agent_id(agent)
    {
        return None;
    }
    let incarnation: Option<i64> = conn.query_row(
        "SELECT a.employee_incarnation FROM approvals a JOIN approval_rule_receipts r
         ON r.generation=a.lifecycle_generation AND r.approval_id=a.id AND r.agent_id=a.agent_id
         WHERE a.id=?1 AND r.generation=?2 AND a.agent_id=?3 AND r.phase=?4 AND r.status=?5
           AND a.status IN ('pending','approved','denied','expired')
           AND EXISTS (SELECT 1 FROM approval_rule_receipts c WHERE c.generation=a.lifecycle_generation
               AND c.phase='created' AND c.status='pending' AND c.approval_id=a.id AND c.agent_id=a.agent_id)
           AND ((a.origin_session_id IS NULL AND a.origin_turn_id IS NULL)
               OR (a.origin_session_id IS NOT NULL AND a.origin_turn_id IS NOT NULL AND EXISTS (
                   SELECT 1 FROM approval_authorized_turn_origins o WHERE o.approval_id=a.id)))
           AND (r.phase <> 'created' OR NOT EXISTS (
               SELECT 1 FROM approval_rule_receipts x WHERE x.generation=r.generation
                   AND x.phase='resolved' AND x.status='cancelled' AND x.approval_id=a.id AND x.agent_id=a.agent_id))",
        params![approval_id, generation, agent, outcome.phase(), outcome.status()], |row| row.get(0),
    ).ok()?;
    super::store::card_consumable(Some(home), agent, incarnation).ok()?;
    let record = super::store::record_in_connection(conn, &ApprovalId::from(approval_id.to_owned())).ok()??;
    let current = match outcome {
        Outcome::Created => matches!(record.status, ApprovalStatus::Pending | ApprovalStatus::Approved
            | ApprovalStatus::Denied | ApprovalStatus::Expired),
        Outcome::Approved => record.status == ApprovalStatus::Approved,
        Outcome::Denied | Outcome::Cancelled => record.status == ApprovalStatus::Denied,
        Outcome::Expired => record.status == ApprovalStatus::Expired,
    };
    current.then_some(record)
}

impl ApprovalBroker {
    pub(crate) async fn pending_rule_events(&self) -> Result<Vec<RuleEvent>, String> {
        verify_live_io()?;
        let conn = self.store.conn.lock().await;
        verify_live_io()?;
        let mut statement = conn.prepare(
            "SELECT generation, phase, approval_id, agent_id, status, occurred_at
             FROM approval_rule_receipts WHERE acked=0 ORDER BY sequence LIMIT 50",
        ).map_err(|e| e.to_string())?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?,
                row.get::<_, String>(2)?, row.get::<_, String>(3)?,
                row.get::<_, String>(4)?, row.get::<_, String>(5)?))
        }).map_err(|e| e.to_string())?;
        rows.map(|row| {
            let (generation, phase, approval_id, agent_id, status, occurred_at) = row.map_err(|e| e.to_string())?;
            let outcome = Outcome::parse(&phase, &status).ok_or("invalid approval rule receipt outcome")?;
            let occurred_at = DateTime::parse_from_rfc3339(&occurred_at)
                .map_err(|_| "invalid approval rule receipt time")?.with_timezone(&Utc);
            if !valid_uuid(&generation) || !valid_uuid(&approval_id) || !duduclaw_core::is_valid_agent_id(&agent_id) {
                return Err("invalid approval rule receipt identity".into());
            }
            Ok(RuleEvent { generation, approval_id, agent_id, outcome, occurred_at })
        }).collect()
    }

    pub(crate) async fn ack_rule_event(&self, event: &RuleEvent) -> Result<(), String> {
        let mut conn = self.store.conn.lock().await;
        let tx = begin_live_write(&mut conn)?;
        tx.execute("UPDATE approval_rule_receipts SET acked=1 WHERE generation=?1 AND phase=?2
            AND approval_id=?3 AND agent_id=?4 AND status=?5 AND acked=0",
            params![event.generation, event.outcome.phase(), event.approval_id, event.agent_id, event.status()])
            .map_err(|e| e.to_string())?;
        commit_live_write(tx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn database() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE approvals (id TEXT PRIMARY KEY, agent_id TEXT, status TEXT, decided_at TEXT,
                decided_by TEXT, origin_session_id TEXT, origin_turn_id TEXT);
            CREATE TABLE approval_turn_origins (approval_id TEXT, session_id TEXT, turn_id TEXT);
            CREATE TABLE cancelled_approval_turns (session_id TEXT, turn_id TEXT);").unwrap();
        conn
    }

    fn migrate(conn: &mut Connection) -> Result<(), String> {
        let tx = begin_live_write(conn)?;
        install_schema(&tx)?;
        commit_live_write(tx)
    }

    #[test]
    fn lifecycle_schema_refuses_loose_view_and_missing_or_changed_authority() {
        for damage in [
            "DROP VIEW approval_authorized_turn_origins;
             CREATE VIEW approval_authorized_turn_origins AS SELECT * FROM approval_turn_origins;",
            "DROP TABLE approval_rule_receipts;",
            "DROP TRIGGER approval_rule_receipt_immutable;",
            "ALTER TABLE approvals DROP COLUMN lifecycle_generation;",
        ] {
            let mut conn = database();
            migrate(&mut conn).unwrap();
            conn.execute_batch(damage).unwrap_or_else(|error| {
                // SQLite prevents deleting a referenced column with the view
                // installed. Recreate the exact view against the missing column.
                assert!(damage.starts_with("ALTER TABLE"), "{error}");
                conn.execute_batch("DROP VIEW approval_authorized_turn_origins;").unwrap();
                conn.execute_batch(damage).unwrap();
                conn.execute_batch(STRICT_SCHEMA).unwrap();
            });
            let before = lifecycle_schema(&conn).unwrap();
            assert!(migrate(&mut conn).is_err(), "{damage}");
            assert_eq!(lifecycle_schema(&conn).unwrap(), before);
        }
    }

    #[test]
    fn lifecycle_schema_preserves_current_receipts_and_only_downgrades_known_preview() {
        for (preview, authority) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut conn = database();
            if preview || authority {
                conn.execute("ALTER TABLE approvals ADD COLUMN lifecycle_generation TEXT", []).unwrap();
            }
            if preview {
                conn.execute_batch(PREVIEW_SCHEMA).unwrap();
                conn.execute_batch("INSERT INTO approvals(id,agent_id,lifecycle_generation) VALUES
                    ('preview','a1','preview-gen'), ('wrong-agent','a1','wrong-gen'), ('unknown','a1','unknown-gen'),
                    ('wrong-approval','a1','wrong-approval-gen'), ('resolved-only','a1','resolved-gen'), ('legacy','a1',NULL);
                    INSERT INTO approval_rule_events VALUES
                    (1,'preview-gen','preview','a1','created','pending','fixture'),
                    (2,'wrong-gen','wrong-agent','a2','created','pending','fixture'),
                    (3,'wrong-approval-gen','other-approval','a1','created','pending','fixture'),
                    (4,'resolved-gen','resolved-only','a1','resolved','approved','fixture');
                    INSERT INTO approval_turn_origins SELECT id,'session','turn' FROM approvals;").unwrap();
            }
            if authority {
                conn.execute_batch(AUTHORITY_SCHEMA).unwrap();
                conn.execute_batch("INSERT INTO approvals(id,agent_id,lifecycle_generation) VALUES ('live','a1','live-gen');
                    INSERT INTO approval_rule_receipts (generation,approval_id,agent_id,phase,status,occurred_at)
                    VALUES ('live-gen','live','a1','created','pending','fixture');").unwrap();
                if preview {
                    conn.execute_batch("INSERT INTO approval_rule_events VALUES
                        (5,'live-gen','live','a1','created','pending','fixture');").unwrap();
                }
            }

            for _ in 0..2 {
                migrate(&mut conn).unwrap();
                let generation = |id: &str| conn.query_row("SELECT lifecycle_generation FROM approvals WHERE id=?1",
                    [id], |row| row.get::<_, Option<String>>(0)).unwrap();
                if preview {
                    assert!(generation("preview").is_none());
                    assert_eq!(generation("wrong-agent").as_deref(), Some("wrong-gen"));
                    assert_eq!(generation("unknown").as_deref(), Some("unknown-gen"));
                    assert_eq!(generation("wrong-approval").as_deref(), Some("wrong-approval-gen"));
                    assert_eq!(generation("resolved-only").as_deref(), Some("resolved-gen"));
                    let origins = conn.prepare("SELECT approval_id FROM approval_authorized_turn_origins ORDER BY approval_id")
                        .unwrap().query_map([], |row| row.get::<_, String>(0)).unwrap()
                        .collect::<rusqlite::Result<Vec<_>>>().unwrap();
                    assert_eq!(origins, ["legacy", "preview"]);
                }
                if authority {
                    assert_eq!(generation("live").as_deref(), Some("live-gen"));
                    let count: i64 = conn.query_row("SELECT count(*) FROM approval_rule_receipts", [], |row| row.get(0)).unwrap();
                    assert_eq!(count, 1);
                }
            }
        }
    }

    #[test]
    fn lifecycle_schema_rolls_back_preview_changes_when_strict_view_cannot_load() {
        let mut conn = database();
        conn.execute_batch("ALTER TABLE approvals ADD COLUMN lifecycle_generation TEXT;
            DROP TABLE approval_turn_origins;").unwrap();
        conn.execute_batch(PREVIEW_SCHEMA).unwrap();
        conn.execute_batch("INSERT INTO approvals(id,agent_id,lifecycle_generation) VALUES ('preview','a1','generation');
            INSERT INTO approval_rule_events VALUES (1,'generation','preview','a1','created','pending','fixture');")
            .unwrap();
        let before = lifecycle_schema(&conn).unwrap();
        assert!(migrate(&mut conn).is_err());
        assert_eq!(lifecycle_schema(&conn).unwrap(), before);
        let current: String = conn.query_row("SELECT lifecycle_generation FROM approvals WHERE id='preview'",
            [], |row| row.get(0)).unwrap();
        assert_eq!(current, "generation");
    }
}
