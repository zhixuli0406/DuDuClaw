//! Private receipts for the two managed delivery sources. Rule fields never
//! include the route, recipient, message, provider response or credentials.
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Map, Value};
use std::{path::Path, sync::OnceLock};

pub const TRIGGER: &str = "delivery_failed";
pub(crate) const CRON: &str = "cron";
pub(crate) const WEB_PUSH: &str = "web_push";
const SCHEMA: &str = include_str!("../../../duduclaw-import/src/autopilot-delivery-failures-v189.sql");

type SchemaObject = (String, String, String, Option<String>);

fn inventory(conn: &Connection) -> rusqlite::Result<Vec<SchemaObject>> {
    let mut stmt = conn.prepare(
        "SELECT type,name,tbl_name,sql FROM main.sqlite_schema
         WHERE tbl_name COLLATE NOCASE='autopilot_delivery_receipts'
            OR lower(name) GLOB 'autopilot_delivery_*'
            OR lower(name) GLOB 'idx_autopilot_delivery_*' ORDER BY name",
    )?;
    let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?;
    rows.collect()
}

fn expected_schema() -> Result<&'static Vec<SchemaObject>, String> {
    static EXPECTED: OnceLock<Result<Vec<SchemaObject>, String>> = OnceLock::new();
    EXPECTED.get_or_init(|| {
        let reference = Connection::open_in_memory().map_err(|e| e.to_string())?;
        reference.execute_batch(SCHEMA).map_err(|e| e.to_string())?;
        inventory(&reference).map_err(|e| e.to_string())
    }).as_ref().map_err(String::clone)
}

pub(crate) fn schema_is_current(conn: &Connection) -> Result<bool, String> {
    let actual = inventory(conn).map_err(|e| e.to_string())?;
    if actual.is_empty() { return Ok(false); }
    if &actual != expected_schema()? { return Err("unrecognized delivery receipt schema".into()); }
    Ok(true)
}

pub(crate) fn install_schema(tx: &Transaction<'_>) -> Result<(), String> {
    if schema_is_current(tx)? { return Ok(()); }
    tx.execute_batch(SCHEMA).map_err(|e| e.to_string())?;
    if !schema_is_current(tx)? { return Err("delivery receipt schema differs after migration".into()); }
    Ok(())
}
#[derive(Debug, Clone)]
pub struct Event {
    pub(crate) id: String,
    pub(crate) source: &'static str,
    pub(crate) occurred_at: DateTime<Utc>,
}

pub(crate) fn pending(conn: &Connection, source: &'static str) -> Result<Vec<Event>, String> {
    let mut stmt = conn.prepare(
        "SELECT id,occurred_at FROM autopilot_delivery_receipts WHERE source=?1
         AND state='rejected' AND acked=0 ORDER BY occurred_at,id LIMIT 50",
    ).map_err(|e| e.to_string())?;
    let rows = stmt.query_map([source], |row| Ok((row.get(0)?, row.get::<_, String>(1)?)))
        .map_err(|e| e.to_string())?;
    rows.map(|row| {
        let (id, time) = row.map_err(|e| e.to_string())?;
        let occurred_at = DateTime::parse_from_rfc3339(&time).map_err(|e| e.to_string())?.with_timezone(&Utc);
        Ok(Event { id, source, occurred_at })
    }).collect()
}

pub(crate) fn ack(conn: &Connection, event: &Event) -> Result<(), String> {
    conn.execute(
        "UPDATE autopilot_delivery_receipts SET acked=1
         WHERE id=?1 AND source=?2 AND state='rejected' AND acked=0",
        params![event.id, event.source],
    ).map(|_| ()).map_err(|e| e.to_string())
}

/// ACK retires polling only. The immutable receipt remains authoritative for
/// a rule run already admitted into the persistent queue.
pub(crate) fn receipt(conn: &Connection, source: &str, id: &str) -> Result<Option<(String, String)>, String> {
    conn.query_row(
        "SELECT subject,generation FROM autopilot_delivery_receipts WHERE id=?1 AND source=?2 AND state='rejected'",
        params![id, source], |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional().map_err(|e| e.to_string())
}

pub(crate) fn claim_cron(home: &Path, subject: &str, generation: &str, occurrence: i64) -> Result<Option<String>, String> {
    let conn = super::budget_events::open_existing(home, true)?.ok_or("delivery receipt store unavailable")?;
    let id = uuid::Uuid::new_v4().to_string();
    let inserted = conn.execute(
        "INSERT INTO autopilot_delivery_receipts(id,source,subject,generation,occurrence,state)
         VALUES (?1,'cron',?2,?3,?4,'claimed')
         ON CONFLICT(source,subject,generation,occurrence) DO NOTHING",
        params![id, subject, generation, occurrence],
    ).map_err(|e| e.to_string())?;
    Ok((inserted == 1).then_some(id))
}

pub(crate) fn complete_cron(home: &Path, id: &str, rejected: bool) -> Result<(), String> {
    let conn = super::budget_events::open_existing(home, true)?.ok_or("delivery receipt store unavailable")?;
    let state = if rejected { "rejected" } else { "closed" };
    let time = rejected.then(|| super::run_ts(Utc::now()));
    let count = conn.execute(
        "UPDATE autopilot_delivery_receipts SET state=?2,occurred_at=?3 WHERE id=?1 AND source='cron' AND state='claimed'",
        params![id, state, time],
    ).map_err(|e| e.to_string())?;
    if count != 1 { return Err("missing cron delivery claim".into()); }
    Ok(())
}

pub(crate) fn reject_push(tx: &Transaction<'_>, notification: &str, device: &str, at: DateTime<Utc>) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO autopilot_delivery_receipts(id,source,subject,generation,occurrence,state,occurred_at)
         VALUES (?1,'web_push',?2,?3,0,'rejected',?4)
         ON CONFLICT(source,subject,generation,occurrence) DO NOTHING",
        params![uuid::Uuid::new_v4().to_string(), notification, device, super::run_ts(at)],
    ).map(|_| ())
}

pub(crate) fn current_owner(home: &Path, fields: &Map<String, Value>) -> Result<Option<(String, String)>, String> {
    let get = |key| fields.get(key).and_then(Value::as_str);
    let (Some(id), Some(source)) = (get("event_id"), get("source")) else { return Ok(None); };
    if fields.len() != 3 || get("event") != Some(TRIGGER)
        || !uuid::Uuid::parse_str(id).is_ok_and(|uuid| uuid.get_version_num() == 4 && uuid.to_string() == id)
    {
        return Ok(None);
    }
    match source {
        CRON => {
            let Some(conn) = super::budget_events::open_existing(home, false)? else { return Ok(None); };
            let Some((subject, generation)) = receipt(&conn, CRON, id)? else { return Ok(None); };
            crate::cron_scheduler::delivery_failure_owner(home, &subject, &generation)
        }
        WEB_PUSH => crate::server::web_push::delivery_failure_owner(home, id),
        _ => Ok(None),
    }
}

impl super::AutopilotStore {
    pub(crate) async fn pending_cron_failures(&self) -> Result<Vec<Event>, String> {
        pending(&*self.conn.lock().await, CRON)
    }

    pub(crate) async fn ack_cron_failure(&self, event: &Event) -> Result<(), String> {
        ack(&*self.conn.lock().await, event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delivery_failure_cron_claim_survives_restart_and_ack_keeps_exact_receipt() {
        let home = crate::fs_safe::gateway_test_home();
        let store = super::super::AutopilotStore::open(home.path()).unwrap();
        let unknown = claim_cron(home.path(), "synthetic-schedule", "generation", 1).unwrap().unwrap();
        let rejected = claim_cron(home.path(), "synthetic-schedule", "generation", 2).unwrap().unwrap();
        let closed = claim_cron(home.path(), "synthetic-schedule", "generation", 3).unwrap().unwrap();
        complete_cron(home.path(), &rejected, true).unwrap();
        complete_cron(home.path(), &closed, false).unwrap();
        drop(store);
        let _store = super::super::AutopilotStore::open(home.path()).unwrap();
        for slot in 1..=3 {
            assert!(claim_cron(home.path(), "synthetic-schedule", "generation", slot).unwrap().is_none());
        }
        assert!(claim_cron(home.path(), "synthetic-schedule", "other-generation", 1).unwrap().is_some());
        let conn = super::super::budget_events::open_existing(home.path(), true).unwrap().unwrap();
        let batch = pending(&conn, CRON).unwrap();
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].id, rejected);
        assert_eq!(receipt(&conn, CRON, &unknown).unwrap(), None);
        assert_eq!(receipt(&conn, CRON, &closed).unwrap(), None);
        assert_eq!(receipt(&conn, WEB_PUSH, &rejected).unwrap(), None);
        ack(&conn, &batch[0]).unwrap();
        ack(&conn, &batch[0]).unwrap();
        assert!(pending(&conn, CRON).unwrap().is_empty());
        assert_eq!(receipt(&conn, CRON, &rejected).unwrap(),
            Some(("synthetic-schedule".into(), "generation".into())));
    }

    #[test]
    fn delivery_failure_schema_installs_atomically_and_reopens() {
        let mut conn = Connection::open_in_memory().unwrap();
        assert!(!schema_is_current(&conn).unwrap());
        let tx = conn.transaction().unwrap();
        install_schema(&tx).unwrap();
        tx.rollback().unwrap();
        assert!(!schema_is_current(&conn).unwrap());
        for _ in 0..2 {
            let tx = conn.transaction().unwrap();
            install_schema(&tx).unwrap();
            tx.commit().unwrap();
            assert!(schema_is_current(&conn).unwrap());
        }
    }
}
