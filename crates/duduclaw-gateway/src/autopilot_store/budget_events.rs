//! Installation-local metered vendor budget receipts.
use super::{AutopilotStore, in_immediate_tx};
use chrono::{DateTime, Utc};
use duduclaw_agent::account_rotator::BudgetMonth;
use rusqlite::{Connection, Transaction, params};
use serde_json::{Map, Value};
use std::{path::Path, sync::OnceLock};

pub const TRIGGER: &str = "vendor_budget_reached";
const DB: &str = "autopilot.db";
const SCHEMA: &str = include_str!("../../../duduclaw-import/src/autopilot-budget-events-v189.sql");

type SchemaObject = (String, String, String, Option<String>);

fn authority_schema(conn: &Connection) -> rusqlite::Result<Vec<SchemaObject>> {
    let mut stmt = conn.prepare(
        "SELECT type,name,tbl_name,sql FROM main.sqlite_schema
         WHERE tbl_name COLLATE NOCASE='autopilot_budget_periods'
            OR lower(name) GLOB 'autopilot_budget_*'
            OR lower(name) GLOB 'idx_autopilot_budget_*'
         ORDER BY name",
    )?;
    let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?;
    rows.collect()
}

pub(super) fn install_schema(tx: &Transaction<'_>) -> Result<(), String> {
    static EXPECTED: OnceLock<Result<Vec<SchemaObject>, String>> = OnceLock::new();
    let expected = EXPECTED.get_or_init(|| {
        let reference = Connection::open_in_memory().map_err(|e| e.to_string())?;
        reference.execute_batch(SCHEMA).map_err(|e| e.to_string())?;
        authority_schema(&reference).map_err(|e| e.to_string())
    }).as_ref().map_err(String::clone)?;

    let actual = authority_schema(tx).map_err(|e| e.to_string())?;
    if &actual == expected {
        return Ok(());
    }
    if !actual.is_empty() {
        return Err("unrecognized autopilot budget authority schema".into());
    }
    tx.execute_batch(SCHEMA).map_err(|e| e.to_string())?;
    if &authority_schema(tx).map_err(|e| e.to_string())? != expected {
        return Err("autopilot budget authority schema differs after migration".into());
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct Event {
    pub(crate) id: String,
    pub(crate) vendor: String,
    pub(crate) month: String,
    pub(crate) occurred_at: DateTime<Utc>,
}

pub(super) fn open_existing(home: &Path, writable: bool) -> Result<Option<crate::approval::PrivateConnection>, String> {
    #[cfg(not(windows))]
    {
        use duduclaw_core::private_sqlite::{self, Access};
        let access = if writable { Access::ReadWrite } else { Access::ReadOnly };
        private_sqlite::open(home, DB, access).map_err(|e| e.to_string())
    }
    #[cfg(windows)]
    {
        use crate::fs_safe::sqlite::{self, Access};
        if !sqlite::private_exists(home, DB)? { return Ok(None); }
        let access = if writable { Access::ReadWrite } else { Access::ReadOnly };
        let directory = home.join(duduclaw_core::private_sqlite::PRIVATE_DIRECTORY);
        sqlite::open_existing(&directory, DB, access).map(crate::approval::PrivateConnection::Disk).map(Some)
    }
}

pub(crate) fn observe(home: &Path, vendor: &str, period: &BudgetMonth, cap: u64, spend: u64) -> Result<(), String> {
    let now = Utc::now();
    if !duduclaw_core::gateway_instance::held(home)
        || crate::vendor_budget::current_limit(home, vendor, now)? != Some((period.clone(), cap))
    {
        return Ok(());
    }
    let Some(conn) = open_existing(home, true)? else { return Ok(()); };
    conn.busy_timeout(std::time::Duration::from_millis(200)).map_err(|e| e.to_string())?;
    observe_period(&conn, vendor, period, cap, spend, now)
}

fn observe_period(
    conn: &Connection, vendor: &str, period: &BudgetMonth, cap: u64, spend: u64, now: DateTime<Utc>,
) -> Result<(), String> {
    let limit = i64::try_from(cap).map_err(|_| "invalid vendor budget cap")?;
    let start = period.start.timestamp();
    let end = period.end.timestamp();
    in_immediate_tx(conn, "observe vendor budget", |conn| {
        // Do not infer a crossing from first-seen overage, a zero cap, or a
        // policy edit. An overlapping calendar cannot open another period.
        conn.execute(
            "INSERT INTO autopilot_budget_periods(vendor,month_key,period_start,period_end,cap,suppressed)
             SELECT ?1,?2,?3,?4,?5,?6 OR EXISTS (
                SELECT 1 FROM autopilot_budget_periods
                WHERE vendor=?1 AND period_start<?4 AND period_end>?3)
             WHERE NOT EXISTS (SELECT 1 FROM autopilot_budget_periods WHERE vendor=?1 AND month_key=?2)",
            params![vendor, period.month_key, start, end, limit, cap == 0 || spend >= cap],
        ).map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE autopilot_budget_periods SET suppressed=1
             WHERE vendor=?1 AND month_key=?2 AND suppressed=0
               AND (period_start<>?3 OR period_end<>?4 OR cap<>?5)",
            params![vendor, period.month_key, start, end, limit],
        ).map_err(|e| e.to_string())?;
        if cap > 0 && spend >= cap {
            conn.execute(
                "UPDATE autopilot_budget_periods SET event_id=?3,occurred_at=?4
                 WHERE vendor=?1 AND month_key=?2 AND suppressed=0 AND event_id IS NULL",
                params![vendor, period.month_key, uuid::Uuid::new_v4().to_string(), super::run_ts(now)],
            ).map_err(|e| e.to_string())?;
        }
        Ok(())
    })
}

pub(crate) fn current_receipt(home: &Path, fields: &Map<String, Value>) -> Result<bool, String> {
    let get = |key| fields.get(key).and_then(Value::as_str);
    let (Some(id), Some(vendor), Some(month)) = (get("event_id"), get("vendor"), get("month_key")) else {
        return Ok(false);
    };
    if fields.len() != 4 || get("event") != Some(TRIGGER) {
        return Ok(false);
    }
    let Some((period, cap)) = crate::vendor_budget::current_limit(home, vendor, Utc::now())? else {
        return Ok(false);
    };
    if cap == 0 || period.month_key != month { return Ok(false); }
    let Some(conn) = open_existing(home, false)? else { return Ok(false); };
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM autopilot_budget_periods
         WHERE event_id=?1 AND vendor=?2 AND month_key=?3 AND cap=?4
           AND period_start=?5 AND period_end=?6 AND suppressed=0)",
        params![id, vendor, month, i64::try_from(cap).map_err(|_| "invalid vendor budget cap")?,
            period.start.timestamp(), period.end.timestamp()],
        |row| row.get(0),
    ).map_err(|e| e.to_string())
}

impl AutopilotStore {
    pub(crate) async fn pending_budget_events(&self) -> Result<Vec<Event>, String> {
        let conn = self.conn.lock().await;
        let mut stmt = conn.prepare(
            "SELECT event_id,vendor,month_key,occurred_at FROM autopilot_budget_periods
             WHERE event_id IS NOT NULL AND acked=0 ORDER BY occurred_at,event_id LIMIT 50",
        ).map_err(|e| e.to_string())?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get::<_, String>(3)?)))
            .map_err(|e| e.to_string())?;
        rows.map(|row| {
            let (id, vendor, month, at) = row.map_err(|e| e.to_string())?;
            let occurred_at = DateTime::parse_from_rfc3339(&at).map_err(|e| e.to_string())?.with_timezone(&Utc);
            Ok(Event { id, vendor, month, occurred_at })
        }).collect()
    }

    pub(crate) async fn ack_budget_event(&self, id: &str) -> Result<(), String> {
        let conn = self.conn.lock().await;
        conn.execute("UPDATE autopilot_budget_periods SET acked=1 WHERE event_id=?1 AND acked=0", [id])
            .map(|_| ()).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const V186: &str = include_str!("../../../duduclaw-import/src/autopilot-v186.sql");
    const OLD_QUEUE: &str = include_str!("../../../duduclaw-import/src/autopilot-approval-queue-v189.sql");
    const OLD_HANDOFF: &str = include_str!("../../../duduclaw-import/src/autopilot-approval-handoff-v189.sql");

    #[test]
    fn budget_schema_startup_installs_fresh_and_upgrades_then_reopens() {
        for legacy in [false, true] {
            let file = tempfile::NamedTempFile::new().unwrap();
            let conn = Connection::open(file.path()).unwrap();
            if legacy {
                conn.execute_batch(V186).unwrap();
                conn.execute_batch(OLD_QUEUE).unwrap();
                conn.execute_batch(OLD_HANDOFF).unwrap();
                conn.execute("INSERT INTO autopilot_approval_handoff_owners VALUES ('legacy','fixture')", []).unwrap();
            }
            AutopilotStore::init_schema(&conn).unwrap();
            let installed = authority_schema(&conn).unwrap();
            let now = "2026-05-10T00:00:00Z".parse().unwrap();
            let period = BudgetMonth::at(now, Some(chrono_tz::UTC));
            observe_period(&conn, "fixture", &period, 10, 9, now).unwrap();
            observe_period(&conn, "fixture", &period, 10, 10, now).unwrap();
            let receipt = |conn: &Connection| -> (String, String) {
                conn.query_row("SELECT event_id,occurred_at FROM autopilot_budget_periods", [],
                    |row| Ok((row.get(0)?, row.get(1)?))).unwrap()
            };
            let before = receipt(&conn);
            conn.execute("UPDATE autopilot_budget_periods SET acked=1 WHERE event_id=?1", [&before.0]).unwrap();
            drop(conn);

            let reopened = Connection::open(file.path()).unwrap();
            AutopilotStore::init_schema(&reopened).unwrap();
            observe_period(&reopened, "fixture", &period, 10, 11, now + chrono::Duration::seconds(1)).unwrap();
            assert_eq!(authority_schema(&reopened).unwrap(), installed);
            assert_eq!(receipt(&reopened), before);
            assert_eq!(reopened.query_row("SELECT acked FROM autopilot_budget_periods", [],
                |row| row.get::<_, i64>(0)).unwrap(), 1);
            assert_eq!(reopened.query_row("SELECT count(*) FROM autopilot_approval_handoff_owners", [],
                |row| row.get::<_, i64>(0)).unwrap(), i64::from(legacy));
        }
    }

    #[test]
    fn budget_schema_startup_rejects_shape_and_rolls_back_prior_migrations() {
        for inventory in [
            SCHEMA.replace(" CHECK(period_end > period_start)", ""),
            format!("{SCHEMA}DROP INDEX idx_autopilot_budget_pending;"),
            format!("{SCHEMA}DROP TRIGGER autopilot_budget_period_retained;"),
            format!("{SCHEMA}CREATE TABLE autopilot_budget_unrecognized (id TEXT);"),
        ] {
            let conn = Connection::open_in_memory().unwrap();
            conn.execute_batch(V186).unwrap();
            conn.execute_batch(OLD_QUEUE).unwrap();
            conn.execute_batch(&inventory).unwrap();
            conn.execute("INSERT INTO autopilot_budget_periods(vendor,month_key,period_start,period_end,cap,suppressed)
                VALUES ('fixture','month',0,1,10,0)", []).unwrap();
            conn.execute_batch("INSERT INTO autopilot_runs(run_id,rule_id,rule_name,rule_hash,event_name,event_ref,dedupe_key,
                fields_json,state,step_count,outcome,created_at,updated_at,gateway_origin)
                VALUES ('fixture','rule','rule','hash','approval_created','event','fixture','{}','settled',1,'completed','now','now',1);
                INSERT INTO autopilot_run_steps(run_id,step_index,step_type,state,idempotency_key,queue_message_id,started_at)
                VALUES ('fixture',0,'delegate','done','step','ap-approval:fixture:0','now');").unwrap();
            let before = authority_schema(&conn).unwrap();
            let result = AutopilotStore::init_schema(&conn);
            assert!(matches!(result, Err(ref message) if message == "unrecognized autopilot budget authority schema"));
            assert!(conn.is_autocommit());
            assert_eq!(authority_schema(&conn).unwrap(), before);
            assert_eq!(conn.query_row("SELECT count(*) FROM autopilot_budget_periods", [],
                |row| row.get::<_, i64>(0)).unwrap(), 1);
            assert_eq!(conn.query_row("SELECT outcome FROM autopilot_runs", [],
                |row| row.get::<_, String>(0)).unwrap(), "completed");
            assert_eq!(conn.query_row("SELECT state FROM autopilot_run_steps", [],
                |row| row.get::<_, String>(0)).unwrap(), "done");
            assert!(!conn.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name='autopilot_approval_handoff_owners')",
                [], |row| row.get::<_, bool>(0)).unwrap());
        }
    }

    #[test]
    fn budget_schema_receipt_and_period_transitions_are_single_direction() {
        let conn = Connection::open_in_memory().unwrap();
        AutopilotStore::init_schema(&conn).unwrap();
        conn.execute("INSERT INTO autopilot_budget_periods(vendor,month_key,period_start,period_end,cap,suppressed)
            VALUES ('fixture','month',0,1,10,0)", []).unwrap();
        assert!(conn.execute("UPDATE autopilot_budget_periods SET acked=1", []).is_err());
        conn.execute("UPDATE autopilot_budget_periods SET event_id='fixture',occurred_at='fixture'", []).unwrap();
        conn.execute("UPDATE autopilot_budget_periods SET acked=1,suppressed=1", []).unwrap();
        for statement in [
            "UPDATE autopilot_budget_periods SET vendor='other'",
            "UPDATE autopilot_budget_periods SET month_key='other'",
            "UPDATE autopilot_budget_periods SET period_start=-1",
            "UPDATE autopilot_budget_periods SET period_end=2",
            "UPDATE autopilot_budget_periods SET cap=11",
            "UPDATE autopilot_budget_periods SET suppressed=0",
            "UPDATE autopilot_budget_periods SET event_id='other'",
            "UPDATE autopilot_budget_periods SET occurred_at='other'",
            "UPDATE autopilot_budget_periods SET event_id=NULL,occurred_at=NULL",
            "UPDATE autopilot_budget_periods SET acked=0",
            "DELETE FROM autopilot_budget_periods",
            "INSERT OR REPLACE INTO autopilot_budget_periods(vendor,month_key,period_start,period_end,cap,suppressed)
                VALUES ('fixture','month',0,1,10,0)",
        ] {
            assert!(conn.execute(statement, []).is_err(), "{statement}");
        }
        let durable = conn.query_row(
            "SELECT event_id,occurred_at,suppressed,acked FROM autopilot_budget_periods",
            [], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, i64>(2)?, row.get::<_, i64>(3)?)),
        ).unwrap();
        assert_eq!(durable, ("fixture".to_owned(), "fixture".to_owned(), 1, 1));
    }

    #[test]
    fn budget_period_requires_observed_crossing_and_retains_identity() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let now = "2026-05-10T00:00:00Z".parse().unwrap();
        let month = BudgetMonth::at(now, Some(chrono_tz::Asia::Taipei));
        let next = BudgetMonth::at(month.end, Some(chrono_tz::Asia::Taipei));
        let conn = Connection::open(file.path()).unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        let event = |conn: &Connection, vendor: &str, month: &BudgetMonth| -> Option<String> {
            conn.query_row("SELECT event_id FROM autopilot_budget_periods WHERE vendor=?1 AND month_key=?2",
                params![vendor, month.month_key], |row| row.get(0)).unwrap()
        };
        for (vendor, first, cap, later, next_cap) in [
            ("crossing", 9, 10, 10, 10),
            ("first-over", 10, 10, 11, 10),
            ("zero", 0, 0, 1, 1),
            ("lowered", 9, 10, 9, 9),
        ] {
            observe_period(&conn, vendor, &month, cap, first, now).unwrap();
            assert_eq!(event(&conn, vendor, &month), None);
            observe_period(&conn, vendor, &month, next_cap, later, now).unwrap();
            assert_eq!(event(&conn, vendor, &month).is_some(), vendor == "crossing");
        }
        let id = event(&conn, "crossing", &month).unwrap();
        drop(conn);
        let conn = Connection::open(file.path()).unwrap();
        observe_period(&conn, "crossing", &month, 10, 20, now).unwrap();
        assert_eq!(event(&conn, "crossing", &month).as_deref(), Some(id.as_str()));
        observe_period(&conn, "crossing", &next, 10, 0, next.start).unwrap();
        observe_period(&conn, "crossing", &next, 10, 10, next.start).unwrap();
        assert_ne!(event(&conn, "crossing", &next).as_deref(), Some(id.as_str()));
        assert!(event(&conn, "crossing", &next).is_some());

        let changed_zone = BudgetMonth::at(now, Some(chrono_tz::UTC));
        observe_period(&conn, "zone", &month, 10, 1, now).unwrap();
        observe_period(&conn, "zone", &changed_zone, 10, 10, now).unwrap();
        assert_eq!(event(&conn, "zone", &month), None);
        let overlap = BudgetMonth::at(month.end, Some(chrono_tz::UTC));
        assert_eq!(overlap.month_key, month.month_key);
        let overlap = BudgetMonth::at(next.end, Some(chrono_tz::Asia::Tokyo));
        // Different local month keys can overlap when the zone moves.
        assert_eq!(overlap.month_key, "2026-07");
        observe_period(&conn, "crossing", &overlap, 10, 0, overlap.start).unwrap();
        observe_period(&conn, "crossing", &overlap, 10, 10, overlap.start).unwrap();
        assert_eq!(event(&conn, "crossing", &overlap), None);
    }
}
