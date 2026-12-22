//! Private ingress. Rule snapshot, capacity and poll advancement commit together.
use super::*;
use crate::approval::payload_hash;
use crate::autopilot_approval::rule_revision_hash;
use crate::odoo_events::assignee::{Source, TRIGGER};
use serde_json::{Map, Value, json};

mod cutover;
mod replay;
pub(crate) use cutover::observe;

pub(super) const SCHEMA: &str =
    include_str!("../../../duduclaw-import/src/autopilot-odoo-v189.sql");
type Object = (String, String, String, Option<String>);
fn definition(conn: &Connection) -> Result<Vec<Object>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT type,name,tbl_name,sql FROM main.sqlite_schema
        WHERE lower(tbl_name) GLOB 'autopilot_odoo_*' OR lower(name) GLOB 'autopilot_odoo_*'
        OR lower(name) GLOB 'idx_odoo_*' ORDER BY name",
        )
        .map_err(|_| STORE)?;
    let rows = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .map_err(|_| STORE)?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|_| STORE.into())
}
fn canonical() -> Result<&'static Vec<Object>, String> {
    static EXPECTED: std::sync::OnceLock<Result<Vec<Object>, String>> = std::sync::OnceLock::new();
    EXPECTED
        .get_or_init(|| {
            let db = Connection::open_in_memory().map_err(|_| STORE)?;
            db.execute_batch(SCHEMA).map_err(|_| STORE)?;
            db.execute_batch(replay::DDL).map_err(|_| STORE)?;
            db.execute_batch(cutover::DDL).map_err(|_| STORE)?;
            definition(&db)
        })
        .as_ref()
        .map_err(String::clone)
}
fn ensure_schema(conn: &Connection) -> Result<(), String> {
    if &definition(conn)? != canonical()? {
        return Err(STORE.into());
    }
    cutover::required(conn)?;
    Ok(())
}

pub(super) fn initialize(conn: &Connection, home: &Path) -> Result<(), String> {
    if &definition(conn)? == canonical()? {
        return ensure_schema(conn);
    }
    in_immediate_tx(conn, "init assignment inbox", |tx| {
        let existing = definition(tx)?;
        if existing.is_empty() {
            tx.execute_batch(SCHEMA).map_err(|_| STORE)?;
            tx.execute_batch(replay::DDL).map_err(|_| STORE)?;
            cutover::install(tx, false)?;
        } else if &existing != canonical()? {
            // Neither an empty inbox nor a replay table proves that R3
            // never discarded history. All exact pre-cutover catalogs migrate.
            replay::upgrade(tx, home)?;
            cutover::install(tx, true)?;
        }
        ensure_schema(tx)
    })
}

const CLAIM: &str = "UPDATE autopilot_odoo_inbox SET lease=?1,due=?2+90,attempts=attempts+1
 WHERE id=(SELECT id FROM autopilot_odoo_inbox WHERE finished IS NULL AND due<=?2
 ORDER BY due,received,id LIMIT 1) AND finished IS NULL AND due<=?2
 RETURNING id,rule_id,rule_hash,source,model,record_id,version,frozen,attempts,max_grant,observe_only";
const FINISH: &str = "UPDATE autopilot_odoo_inbox SET result=?3,finished=?4,lease=NULL,frozen=NULL
 WHERE id=?1 AND lease=?2 AND finished IS NULL AND due>?4";
const RETRY: &str = "UPDATE autopilot_odoo_inbox SET last_error=?3,due=?4,lease=NULL
 WHERE id=?1 AND lease=?2 AND finished IS NULL";
const PIN: &str = "UPDATE autopilot_odoo_inbox SET frozen=?3
 WHERE id=?1 AND lease=?2 AND finished IS NULL AND due>?4 AND (frozen IS NULL OR frozen=?3)";
const INSERT: &str = "INSERT INTO autopilot_odoo_inbox
 (id,rule_id,rule_hash,source,model,record_id,version,received,due,max_grant,observe_only)
 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?8,?9,?10) ON CONFLICT(id) DO NOTHING";
const ROOM: &str = "SELECT count(*)<=4096 FROM autopilot_odoo_inbox WHERE finished IS NULL";
pub(crate) const NO_RULE: &str = "odoo_no_assignment_rule";
const STORE: &str = "odoo_assignment_storage_unavailable";
pub(crate) struct Receipt {
    pub id: String,
    pub rule: String,
    pub revision: String,
    pub source: Source,
    pub model: String,
    pub record: i64,
    pub version: String,
    pub frozen: Option<Map<String, Value>>,
    pub attempts: i64,
    pub max_grant: i64,
    pub observe_only: bool,
    lease: String,
}

pub(crate) fn edit_grants<T>(
    home: &Path,
    f: impl FnOnce(&Connection) -> Result<T, String>,
) -> Result<T, String> {
    let conn = open(home)?;
    in_immediate_tx(&conn, "Odoo delegation", f)
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

pub(crate) fn rules(conn: &Connection) -> Result<Vec<AutopilotRuleRow>, String> {
    let select = RULE_SELECT.strip_suffix("WHERE id = ?1").ok_or(STORE)?;
    let query = format!("{select}WHERE enabled=1 AND trigger_event=?1 ORDER BY id");
    let mut stmt = conn.prepare(&query).map_err(|_| STORE)?;
    let rows = stmt.query_map([TRIGGER], row_to_rule).map_err(|_| STORE)?;
    rows.collect::<rusqlite::Result<_>>()
        .map_err(|_| STORE.into())
}

pub(crate) fn open(home: &Path) -> Result<crate::approval::PrivateConnection, String> {
    let (conn, path) = crate::approval::open_private_sqlite(home, "autopilot.db", "autopilot")?;
    conn.execute_batch("PRAGMA busy_timeout=250; PRAGMA synchronous=FULL;")
        .map_err(|_| STORE)?;
    crate::approval::secure_private_sidecars(&path, "autopilot")?;
    ensure_schema(&conn)?;
    Ok(conn)
}

pub(crate) fn same_rule(home: &Path, rule: &AutopilotRuleRow) -> Result<bool, String> {
    let conn = open(home)?;
    let current = conn
        .query_row(RULE_SELECT, [&rule.id], row_to_rule)
        .optional()
        .map_err(|_| STORE)?;
    Ok(current.is_some_and(|r| r.enabled && rule_revision_hash(&r) == rule_revision_hash(rule)))
}

pub(crate) fn poll_position(
    conn: &Connection,
    key: &str,
    model: &str,
) -> Result<Option<String>, String> {
    conn.query_row(
        "SELECT position FROM autopilot_odoo_poll WHERE source=?1 AND model=?2",
        params![key, model],
        |r| r.get(0),
    )
    .optional()
    .map_err(|_| STORE.into())
}

pub(crate) async fn accept(
    home: &Path,
    source: Source,
    batch: Vec<(String, i64, String)>,
    cursor: Option<(String, String, String, Option<String>)>,
) -> Result<(), String> {
    if batch.is_empty() && cursor.is_none() {
        return Ok(());
    }
    let home = home.to_owned();
    tokio::task::spawn_blocking(move || {
        let (section, database) = Source::replay_namespace(&home).ok_or(STORE)?;
        if !source.matches_section(&section) {
            return Err(STORE.into());
        }
        let conn = open(&home)?;
        if !duduclaw_core::gateway_instance::held(&home) {
            return Err(STORE.into());
        }
        let raw = serde_json::to_string(&source).map_err(|_| STORE)?;
        in_immediate_tx(&conn, "accept Odoo", |tx| {
            ensure_schema(tx)?;
            if source.polled() != cursor.is_some() {
                return Err(STORE.into());
            }
            if cursor.is_none() && batch.len() != 1 {
                return Err(STORE.into());
            }
            let batch = replay::reserve(tx, &source, &section, &database, batch)?;
            let at = now();
            tx.execute(
                "DELETE FROM autopilot_odoo_inbox WHERE finished IS NOT NULL AND finished<?1",
                [at.saturating_sub(604800)],
            )
            .map_err(|_| STORE)?;
            // A lost webhook ACK remains valid even if rules have since changed.
            if batch.is_empty() && cursor.is_none() {
                if !duduclaw_core::gateway_instance::held(&home) || !source.current(&home) {
                    return Err(STORE.into());
                }
                return Ok(());
            }
            let enabled = rules(tx)?;
            if enabled.is_empty() {
                return Err(NO_RULE.into());
            }
            for rule in enabled {
                let rev = rule_revision_hash(&rule);
                for (model, record, version, cap, observe_only) in &batch {
                    let id = payload_hash(&json!([raw, model, record, version, rule.id, rev]));
                    tx.execute(
                        INSERT,
                        params![
                            id,
                            rule.id,
                            rev,
                            raw,
                            model,
                            record,
                            version,
                            at,
                            cap,
                            observe_only
                        ],
                    )
                    .map_err(|_| STORE)?;
                }
            }
            if !tx
                .query_row(ROOM, [], |r| r.get::<_, bool>(0))
                .map_err(|_| STORE)?
            {
                return Err("odoo_assignment_full".into());
            }
            if let Some((key, model, position, previous)) = &cursor {
                if poll_position(tx, key, model)? != *previous {
                    return Err(STORE.into());
                }
                tx.execute(
                    "INSERT INTO autopilot_odoo_poll VALUES(?1,?2,?3)
                 ON CONFLICT(source,model) DO UPDATE SET position=excluded.position",
                    params![key, model, position],
                )
                .map_err(|_| STORE)?;
            }
            if !duduclaw_core::gateway_instance::held(&home) || !source.current(&home) {
                return Err(STORE.into());
            }
            Ok(())
        })
    })
    .await
    .map_err(|_| STORE)?
}

impl AutopilotStore {
    pub(crate) async fn resume_approved_assignment(
        &self,
        run: &AutopilotRunRow,
    ) -> Result<(), String> {
        let conn = self.conn.lock().await;
        in_immediate_tx(&conn, "resume Odoo approval", |tx| {
            let n=tx.execute("UPDATE autopilot_run_steps SET state='pending',started_at=NULL
                WHERE run_id=?1 AND step_index=?2 AND state='running' AND queue_message_id IS NULL
                AND EXISTS(SELECT 1 FROM autopilot_approval_dispatch d JOIN autopilot_runs r ON r.run_id=d.run_id
                WHERE d.dispatch_id=autopilot_run_steps.dispatch_id AND d.run_id=?1 AND d.step_index=?2
                AND d.state='settled' AND d.outcome=?3 AND d.approval_id IS NOT NULL AND r.step_index=?2
                AND r.state='awaiting_approval' AND r.event_name='odoo_assignee' AND r.rule_hash=d.rule_hash
                AND r.rule_id=d.rule_id AND r.event_ref=d.event_ref AND r.event_name=d.event_name)",
                params![run.run_id,run.step_index,crate::autopilot_approval::RESULT_SUCCESS]).map_err(|_|STORE)?;
            if n != 1 {
                return Err(STORE.into());
            }
            if tx.execute("UPDATE autopilot_runs SET state='pending',next_at=NULL WHERE run_id=?1 AND step_index=?2 AND state='awaiting_approval'",
                params![run.run_id,run.step_index]).map_err(|_|STORE)?!=1{return Err(STORE.into());}
            Ok(())
        })
    }

    pub(crate) async fn odoo_claim(&self) -> Result<Option<Receipt>, String> {
        let conn = self.conn.lock().await;
        ensure_schema(&conn)?;
        if !conn.query_row("SELECT EXISTS(SELECT 1 FROM autopilot_odoo_inbox WHERE finished IS NULL AND due<=?1)",[now()],|r|r.get::<_,bool>(0)).map_err(|_|STORE)? {
            return Ok(None);
        }
        let lease = uuid::Uuid::new_v4().to_string();
        let decode = |s: String| rusqlite::Error::InvalidParameterName(s);
        conn.query_row(CLAIM, params![lease, now()], |r| {
            let source = serde_json::from_str(&r.get::<_, String>(3)?)
                .map_err(|_| decode("source".into()))?;
            let frozen = r
                .get::<_, Option<String>>(7)?
                .map(|s| serde_json::from_str(&s))
                .transpose()
                .map_err(|_| decode("fields".into()))?;
            Ok(Receipt {
                id: r.get(0)?,
                rule: r.get(1)?,
                revision: r.get(2)?,
                source,
                model: r.get(4)?,
                record: r.get(5)?,
                version: r.get(6)?,
                frozen,
                attempts: r.get(8)?,
                max_grant: r.get(9)?,
                observe_only: r.get(10)?,
                lease: lease.clone(),
            })
        })
        .optional()
        .map_err(|_| STORE.into())
    }

    pub(crate) async fn odoo_pin(
        &self,
        item: &Receipt,
        fields: &Map<String, Value>,
    ) -> Result<(), String> {
        let raw = serde_json::to_string(fields).map_err(|_| STORE)?;
        let conn = self.conn.lock().await;
        ensure_schema(&conn)?;
        if conn
            .execute(PIN, params![item.id, item.lease, raw, now()])
            .map_err(|_| STORE)?
            != 1
        {
            return Err(STORE.into());
        }
        Ok(())
    }

    pub(crate) async fn odoo_finish(
        &self,
        item: &Receipt,
        result: &str,
        retry: bool,
    ) -> Result<(), String> {
        let conn = self.conn.lock().await;
        ensure_schema(&conn)?;
        in_immediate_tx(&conn, "settle Odoo", |tx| {
            let at = now();
            let due = at + item.attempts.clamp(1, 60) * 5;
            let n = if retry {
                tx.execute(RETRY, params![item.id, item.lease, result, due])
            } else {
                tx.execute(FINISH, params![item.id, item.lease, result, at])
            }
            .map_err(|_| STORE)?;
            if n != 1 {
                return Err(STORE.into());
            }
            if result != "accepted" {
                // Keep a reason for observation-only failures without adding
                // the record identifier to the rule's long-lived history.
                let detail = if item.observe_only {
                    result.to_owned()
                } else {
                    format!("{} {}#{}", result, item.model, item.record)
                };
                let id = format!("odoo:{}:{}", item.id, if retry { "retry" } else { "final" });
                tx.execute("INSERT INTO autopilot_history(id,rule_id,rule_name,triggered_at,result,details)
                 VALUES(?1,?2,COALESCE((SELECT name FROM autopilot_rules WHERE id=?2),'Odoo'),?3,?4,?5)
                 ON CONFLICT(id) DO NOTHING",params![id,item.rule,chrono::Utc::now().to_rfc3339(),
                    if retry {"odoo_retry"} else {"odoo_rejected"},detail])
                    .map_err(|_|STORE)?;
            }
            Ok(())
        })
    }
}
