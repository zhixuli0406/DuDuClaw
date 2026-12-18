//! Approval-event dispatch receipts share the run and rule writer fence.

use super::{AutopilotStore, RuleFence, in_immediate_tx, runs::{self, AutopilotRunRow, RUN_COLUMNS}};
use crate::message_queue::{MessageQueue, MessageStatus, QueueMessage};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use std::{collections::HashSet, sync::{Mutex, OnceLock}};

const QUEUE_SCHEMA: &str = include_str!("../../../duduclaw-import/src/autopilot-approval-queue-v189.sql");
const HANDOFF_SCHEMA: &str = include_str!("../../../duduclaw-import/src/autopilot-approval-handoff-v189.sql");

type SchemaObject = (String, String, String, Option<String>);

fn authority_schema(conn: &Connection) -> rusqlite::Result<Vec<SchemaObject>> {
    // Inspect both the reserved namespaces and all objects attached to the
    // ledgers, including SQLite's constraint indexes.
    let mut stmt = conn.prepare(
        "SELECT type,name,tbl_name,sql FROM main.sqlite_schema
         WHERE tbl_name COLLATE NOCASE IN ('autopilot_approval_queue','autopilot_approval_handoff_owners')
            OR lower(name) GLOB 'autopilot_approval_queue*'
            OR lower(name) GLOB 'autopilot_approval_handoff_*'
         ORDER BY name",
    )?;
    let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?;
    rows.collect()
}

fn canonical_schemas() -> Result<&'static (Vec<SchemaObject>, Vec<SchemaObject>), String> {
    static SCHEMAS: OnceLock<Result<(Vec<SchemaObject>, Vec<SchemaObject>), String>> = OnceLock::new();
    SCHEMAS.get_or_init(|| {
        // Let the same SQLite library normalize the canonical DDL it records.
        let expected = Connection::open_in_memory().map_err(|e| e.to_string())?;
        expected.execute_batch(QUEUE_SCHEMA).map_err(|e| e.to_string())?;
        let queue_only = authority_schema(&expected).map_err(|e| e.to_string())?;
        expected.execute_batch(HANDOFF_SCHEMA).map_err(|e| e.to_string())?;
        let complete = authority_schema(&expected).map_err(|e| e.to_string())?;
        Ok((queue_only, complete))
    }).as_ref().map_err(String::clone)
}

/// Run under the store startup transaction, including the final comparison.
pub(super) fn install_schema(tx: &rusqlite::Transaction<'_>) -> Result<(), String> {
    let (queue_only, complete) = canonical_schemas()?;
    let snapshot = authority_schema(tx).map_err(|e| e.to_string())?;
    if &snapshot == complete {
        return Ok(());
    }
    if snapshot.is_empty() {
        tx.execute_batch(QUEUE_SCHEMA).map_err(|e| e.to_string())?;
    } else if &snapshot != queue_only {
        return Err("unrecognized autopilot approval queue or handoff authority schema".into());
    }

    // The preview marked an enqueue as done. There is no authoritative
    // downstream result for those steps, so retire them without replay.
    tx.execute_batch(
        "UPDATE autopilot_runs SET state='settled',outcome='handoff_unknown',
            detail='approval_handoff_before_receipts',next_at=NULL,lease_owner=NULL,lease_until=NULL,
            notice_pending=0,notice_push_state=NULL,notice_push_next_at=NULL
         WHERE event_name IN ('approval_created','approval_resolved') AND (state<>'settled' OR outcome='completed')
             AND EXISTS (SELECT 1 FROM autopilot_run_steps s WHERE s.run_id=autopilot_runs.run_id
                 AND s.state='done' AND s.queue_message_id GLOB 'ap-approval:*');
         UPDATE autopilot_run_steps SET state='failed',detail='approval_handoff_before_receipts'
         WHERE state='done' AND queue_message_id GLOB 'ap-approval:*'
             AND EXISTS (SELECT 1 FROM autopilot_runs r WHERE r.run_id=autopilot_run_steps.run_id
                 AND r.detail='approval_handoff_before_receipts');",
    ).map_err(|e| e.to_string())?;
    tx.execute_batch(HANDOFF_SCHEMA).map_err(|e| e.to_string())?;
    if &authority_schema(tx).map_err(|e| e.to_string())? != complete {
        return Err("autopilot approval handoff schema differs after migration".into());
    }
    Ok(())
}

fn process_owner() -> &'static str {
    static OWNER: OnceLock<String> = OnceLock::new();
    OWNER.get_or_init(|| uuid::Uuid::new_v4().to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HandoffResult { Delivered, Rejected, Unknown }

#[derive(Clone, Copy)]
pub(crate) enum HandoffUpdate<'a> {
    Reject(&'a str),
    Runtime(&'a ActiveClaim, HandoffResult, &'a str),
    RecoverPriorProcess,
    ReconcileQueue,
}

fn active_claims() -> &'static Mutex<HashSet<String>> {
    static CLAIMS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    CLAIMS.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Held by the dispatcher across the runtime and settlement. The persistent
/// owner separates processes, and this token protects concurrent same-process
/// sweeps until the in-flight dispatcher actually leaves.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ActiveClaim { message_id: String }

impl ActiveClaim {
    fn begin(message_id: &str) -> Result<Self, String> {
        if !active_claims().lock().map_err(|_| "approval activity unavailable")?.insert(message_id.to_owned()) {
            return Err("approval handoff is already active".into());
        }
        Ok(Self { message_id: message_id.into() })
    }
}

impl Drop for ActiveClaim {
    fn drop(&mut self) {
        if let Ok(mut active) = active_claims().lock() { active.remove(&self.message_id); }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Projection {
    pub(crate) target: String,
    pub(crate) kind: String,
    pub(crate) material_hash: String,
    pub(crate) skill: Option<(String, String)>,
}

pub(crate) fn material_hash(message: &QueueMessage) -> String {
    crate::approval::payload_hash(&crate::execution_source::queue_material(message))
}

pub(crate) struct Receipt {
    pub(crate) run: AutopilotRunRow,
    pub(crate) step_index: i64,
    pub(crate) step_state: String,
    step_detail: Option<String>,
    pub(crate) projection: Projection,
    pub(crate) claimed: bool,
}

impl Receipt {
    pub(crate) fn matches_message(&self, message: &QueueMessage) -> bool {
        self.run.gateway_origin
            && crate::autopilot_scope::is_protected_trigger(&self.run.event_name)
            && message.sender == "autopilot"
            && message.autopilot_rule_id.as_deref() == Some(self.run.rule_id.as_str())
            && message.autopilot_department == self.run.owner_department
            && message.target == self.projection.target
            && material_hash(message) == self.projection.material_hash
    }

    pub(crate) fn enqueue_in_progress(&self) -> bool {
        self.step_state == runs::STEP_RUNNING && self.run.state == runs::RUN_RUNNING
            && self.run.step_index == self.step_index && self.run.outcome.is_none()
    }

    pub(crate) fn awaiting_handoff(&self) -> bool {
        self.run.state == runs::RUN_AWAITING_HANDOFF && self.run.step_index == self.step_index
            && self.step_state == runs::STEP_ENQUEUED && self.run.outcome.is_none()
    }

    pub(crate) fn is_claimed_handoff(&self) -> bool {
        self.claimed && (self.awaiting_handoff()
            || matches!(self.step_state.as_str(), runs::STEP_DONE | runs::STEP_FAILED))
    }
}

impl RuleFence<'_> {
    /// The running transition and receipt must commit before enqueue. During
    /// recovery compare against the original projection and the same step fence.
    pub(crate) fn seal_approval_message(
        &self, run: &AutopilotRunRow, lease_owner: &str, now: DateTime<Utc>, message_id: &str,
        expected: &Projection, recovering: bool,
    ) -> Result<bool, String> {
        let active: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM autopilot_runs WHERE run_id=?1 AND step_index=?2
                AND state='running' AND lease_owner=?3 AND lease_until>=?4 AND rule_hash=?5)",
            params![run.run_id, run.step_index, lease_owner, runs::run_ts(now), run.rule_hash],
            |row| row.get(0),
        ).map_err(|e| e.to_string())?;
        if !active { return Ok(false); }
        if !recovering {
            if !self.mark_step_running(&run.run_id, run.step_index, lease_owner, now)? {
                return Ok(false);
            }
            let bound = self.conn.execute(
                "UPDATE autopilot_run_steps SET queue_message_id=?3
                 WHERE run_id=?1 AND step_index=?2 AND state='running' AND step_type=?4
                   AND queue_message_id IS NULL",
                params![run.run_id, run.step_index, message_id, expected.kind],
            ).map_err(|e| e.to_string())?;
            if bound != 1 { return Err("approval step queue binding missing".into()); }
            let (skill_name, skill_hash) = expected.skill.as_ref().map(|(name, hash)| {
                (Some(name.as_str()), Some(hash.as_str()))
            }).unwrap_or_default();
            let inserted = self.conn.execute(
                "INSERT INTO autopilot_approval_queue
                 (message_id,run_id,step_index,step_key,started_at,rule_hash,target,kind,material_hash,skill_name,skill_hash)
                 SELECT ?3,s.run_id,s.step_index,s.idempotency_key,s.started_at,?4,?5,?6,?7,?8,?9
                 FROM autopilot_run_steps s WHERE s.run_id=?1 AND s.step_index=?2",
                params![run.run_id, run.step_index, message_id, run.rule_hash, expected.target, expected.kind,
                    expected.material_hash, skill_name, skill_hash],
            ).map_err(|e| e.to_string())?;
            if inserted != 1 { return Err("approval queue receipt missing".into()); }
        }
        Ok(self.approval_queue_receipt(message_id)?.is_some_and(|receipt| {
            receipt.run.run_id == run.run_id && receipt.step_index == run.step_index
                && receipt.step_state == runs::STEP_RUNNING && !receipt.claimed
                && receipt.projection == *expected
        }))
    }

    pub(crate) fn approval_queue_receipt(&self, message_id: &str) -> Result<Option<Receipt>, String> {
        queue_receipt(&self.conn, message_id)
    }

    pub(crate) fn claim_approval_queue_receipt(&self, message_id: &str) -> Result<Option<ActiveClaim>, String> {
        let claimed = self.conn.execute(
            "UPDATE autopilot_approval_queue SET claimed=1 WHERE message_id=?1 AND claimed=0",
            [message_id],
        ).map_err(|e| e.to_string())?;
        if claimed != 1 { return Ok(None); }
        self.conn.execute("INSERT INTO autopilot_approval_handoff_owners (message_id,owner) VALUES (?1,?2)",
            params![message_id, process_owner()]).map_err(|e| e.to_string())?;
        ActiveClaim::begin(message_id).map(Some)
    }
}

fn queue_receipt(conn: &Connection, message_id: &str) -> Result<Option<Receipt>, String> {
        let binding = conn.query_row(
            "SELECT p.run_id,p.step_index,s.state,p.target,p.kind,p.material_hash,p.skill_name,p.skill_hash,p.claimed,s.detail
             FROM autopilot_approval_queue p JOIN autopilot_run_steps s ON s.run_id=p.run_id AND s.step_index=p.step_index
             JOIN autopilot_runs r ON r.run_id=p.run_id
             WHERE p.message_id=?1 AND s.queue_message_id=p.message_id AND s.idempotency_key=p.step_key
                AND s.started_at=p.started_at AND s.step_type=p.kind AND r.rule_hash=p.rule_hash",
            [message_id], |row| Ok((
                row.get::<_, String>(0)?, row.get(1)?, row.get(2)?,
                Projection { target: row.get(3)?, kind: row.get(4)?, material_hash: row.get(5)?,
                    skill: row.get::<_, Option<String>>(6)?.zip(row.get::<_, Option<String>>(7)?) },
                row.get(8)?, row.get(9)?,
            )),
        ).optional().map_err(|e| e.to_string())?;
    let Some((id, step_index, step_state, projection, claimed, step_detail)) = binding else { return Ok(None); };
        let run = conn.query_row(&format!("SELECT {RUN_COLUMNS} FROM autopilot_runs WHERE run_id=?1"),
            [&id], runs::row_to_run).map_err(|e| e.to_string())?;
    Ok(Some(Receipt { run, step_index, step_state, projection, claimed, step_detail }))
}

impl AutopilotStore {
    /// Enqueue is durable, but the dispatcher has not yet handed off the work.
    pub(crate) async fn park_approval_handoff(
        &self, run: &AutopilotRunRow, lease_owner: &str, message_id: &str, now: DateTime<Utc>,
    ) -> Result<bool, String> {
        let conn = self.conn.lock().await;
        in_immediate_tx(&conn, "park approval handoff", |conn| {
            let receipt = queue_receipt(conn, message_id)?.ok_or("approval enqueue receipt missing")?;
            if receipt.run.run_id != run.run_id || receipt.step_index != run.step_index
                || receipt.step_state != runs::STEP_RUNNING || receipt.claimed
            {
                return Err("approval enqueue fence changed".into());
            }
            let changed = conn.execute(
                "UPDATE autopilot_runs SET state='awaiting_handoff', detail=NULL,next_at=NULL,lease_owner=NULL,lease_until=NULL,updated_at=?4
                 WHERE run_id=?1 AND step_index=?2 AND state='running' AND lease_owner=?3 AND lease_until>=?4",
                params![run.run_id, run.step_index, lease_owner, runs::run_ts(now)],
            ).map_err(|e| e.to_string())?;
            if changed == 0 { return Ok(false); }
            let step = conn.execute("UPDATE autopilot_run_steps SET state='enqueued'
                WHERE run_id=?1 AND step_index=?2 AND state='running' AND queue_message_id=?3",
                params![run.run_id, run.step_index, message_id]).map_err(|e| e.to_string())?;
            if step != 1 { return Err("approval enqueue step changed".into()); }
            Ok(true)
        })
    }

    /// Mutate either ledger only after both the sealed receipt and the actual
    /// queue row agree. Commit the private result before the public queue row.
    pub(crate) async fn update_approval_handoff(
        &self, queue: &MessageQueue, message: &QueueMessage, update: HandoffUpdate<'_>, now: DateTime<Utc>,
    ) -> Result<bool, String> {
        let fence = self.writer_fence().await?;
        let Some(receipt) = fence.approval_queue_receipt(&message.id)? else { return Ok(false); };
        if !receipt.matches_message(message)
            || (!receipt.awaiting_handoff() && !receipt.is_claimed_handoff() && receipt.run.state != runs::RUN_SETTLED)
        {
            return Ok(false);
        }
        let owner: Option<String> = fence.conn.query_row(
            "SELECT owner FROM autopilot_approval_handoff_owners WHERE message_id=?1",
            [&message.id], |row| row.get(0),
        ).optional().map_err(|e| e.to_string())?;
        let same_process = owner.as_deref() == Some(process_owner());

        queue.with_approval_row(message, |queue_tx, current| {
            let (outcome, detail) = match update {
                HandoffUpdate::Runtime(claim, outcome, detail) => {
                    if !receipt.claimed || !same_process || claim.message_id != current.id
                        || current.status != MessageStatus::Acked
                        || !finish_handoff(&fence.conn, &receipt, outcome, now)?
                    {
                        return Ok(false);
                    }
                    (outcome, detail)
                }
                HandoffUpdate::Reject(detail) => {
                    if receipt.claimed || !matches!(current.status, MessageStatus::Pending | MessageStatus::Acked) {
                        return Ok(false);
                    }
                    finish_handoff(&fence.conn, &receipt, HandoffResult::Rejected, now)?;
                    (HandoffResult::Rejected, detail)
                }
                HandoffUpdate::RecoverPriorProcess | HandoffUpdate::ReconcileQueue if receipt.is_claimed_handoff() => {
                    if (matches!(update, HandoffUpdate::RecoverPriorProcess)
                        && (same_process || !matches!(current.status, MessageStatus::Pending | MessageStatus::Acked)))
                        || active_claims().lock().map_err(|_| "approval activity unavailable")?.contains(&current.id)
                    {
                        return Ok(false);
                    }
                    match (receipt.step_state.as_str(), receipt.step_detail.as_deref()) {
                        (runs::STEP_DONE, _) if owner.is_some() => (HandoffResult::Delivered, "審批事件派發已確認"),
                        (runs::STEP_DONE, _) => (HandoffResult::Unknown, "審批事件已領取，佇列回執未確認"),
                        (runs::STEP_FAILED, Some("delivery_failed")) => (HandoffResult::Rejected, "審批事件派發失敗"),
                        (runs::STEP_FAILED, Some("handoff_unknown" | "approval_handoff_before_receipts")) =>
                            (HandoffResult::Unknown, "審批事件已領取，佇列回執未確認"),
                        _ if receipt.awaiting_handoff() => {
                            finish_handoff(&fence.conn, &receipt, HandoffResult::Unknown, now)?;
                            (HandoffResult::Unknown, "審批事件已領取，佇列回執未確認")
                        }
                        _ => return Ok(false),
                    }
                }
                HandoffUpdate::ReconcileQueue if !receipt.claimed && current.status == MessageStatus::Acked => {
                    if receipt.awaiting_handoff() && current.retry_count < 3 {
                        queue_tx.execute("UPDATE message_queue SET status='pending', retry_count=retry_count+1, acked_at=NULL
                            WHERE id=?1 AND status='acked'", [&current.id]).map_err(|e| e.to_string())?;
                        fence.release()?;
                        return Ok(true);
                    }
                    finish_handoff(&fence.conn, &receipt, HandoffResult::Rejected, now)?;
                    (HandoffResult::Rejected, "Timeout: unacked after 60s, retries exhausted")
                }
                _ => return Ok(false),
            };
            fence.release()?;
            if matches!(current.status, MessageStatus::Pending | MessageStatus::Acked) {
                let (status, response, error) = if outcome == HandoffResult::Delivered {
                    ("done", Some(detail), None)
                } else {
                    ("failed", None, Some(detail))
                };
                let masked = duduclaw_security::credential_detect::mask;
                queue_tx.execute("UPDATE message_queue SET status=?2,response=?3,error=?4,completed_at=?5 WHERE id=?1",
                    params![current.id, status, response.map(masked), error.map(masked), runs::run_ts(now)])
                    .map_err(|e| e.to_string())?;
            }
            Ok(true)
        }).await.map(Option::unwrap_or_default)
    }

    pub(crate) async fn recover_previous_approval_handoffs(&self, queue: &MessageQueue, now: DateTime<Utc>) -> Result<(), String> {
        let open_ids = queue.open_approval_handoff_ids().await?;
        if open_ids.is_empty() { return Ok(()); }
        let ids = {
            let conn = self.conn.lock().await;
            let mut claimed_by_prior_process = conn.prepare("SELECT EXISTS (
                SELECT 1 FROM autopilot_approval_queue q
                LEFT JOIN autopilot_approval_handoff_owners o ON o.message_id=q.message_id
                WHERE q.message_id=?1 AND q.claimed=1 AND (o.owner IS NULL OR o.owner<>?2))")
                .map_err(|e| e.to_string())?;
            let mut ids = Vec::new();
            for id in open_ids {
                let prior: bool = claimed_by_prior_process.query_row(params![id, process_owner()], |row| row.get(0))
                    .map_err(|e| e.to_string())?;
                if prior { ids.push(id); }
            }
            ids
        };
        for id in ids {
            if let Some(message) = queue.get_by_id(&id).await? {
                self.update_approval_handoff(queue, &message, HandoffUpdate::RecoverPriorProcess, now).await?;
            }
        }
        Ok(())
    }
}

fn finish_handoff(
    conn: &Connection, receipt: &Receipt, outcome: HandoffResult, now: DateTime<Utc>,
) -> Result<bool, String> {
    if !receipt.awaiting_handoff() { return Ok(false); }
    let index = receipt.step_index;
    if index < 0 || index >= receipt.run.step_count { return Err("invalid approval handoff step".into()); }
    let (step_state, detail) = match outcome {
        HandoffResult::Delivered => ("done", None),
        HandoffResult::Rejected => ("failed", Some("delivery_failed")),
        HandoffResult::Unknown => ("failed", Some("handoff_unknown")),
    };
    let finished = detail.is_some() || index + 1 == receipt.run.step_count;
    let now = runs::run_ts(now);
    let updated = conn.execute("UPDATE autopilot_run_steps SET state=?3,detail=?4,finished_at=?5
        WHERE run_id=?1 AND step_index=?2 AND state='enqueued'",
        params![receipt.run.run_id, index, step_state, detail, now]).map_err(|e| e.to_string())?;
    if updated != 1 { return Err("approval handoff step changed".into()); }
    let advanced = conn.execute("UPDATE autopilot_runs SET state=?3,step_index=?4,outcome=?5,detail=?6,updated_at=?7
        WHERE run_id=?1 AND step_index=?2 AND state='awaiting_handoff'",
        params![receipt.run.run_id, index, if finished { "settled" } else { "pending" },
            if finished { index } else { index + 1 },
            if finished { detail.or(Some("completed")) } else { None }, detail, now]).map_err(|e| e.to_string())?;
    if advanced != 1 { return Err("approval handoff run changed".into()); }
    conn.execute(
        "INSERT OR IGNORE INTO autopilot_history (id,rule_id,rule_name,triggered_at,result,details)
         VALUES (?1,?2,?3,?4,?5,?6)",
        params![format!("run:{}:step:{index}", receipt.run.run_id), receipt.run.rule_id, receipt.run.rule_name,
            now, if outcome == HandoffResult::Delivered { "step_done" } else { "step_failed" }, detail],
    ).map_err(|e| e.to_string())?;
    Ok(true)
}

#[cfg(test)]
mod schema_tests {
    use super::*;

    const V186: &str = include_str!("../../../duduclaw-import/src/autopilot-v186.sql");

    fn startup_snapshot(conn: &Connection) -> Vec<SchemaObject> {
        let mut stmt = conn.prepare("SELECT type,name,tbl_name,sql FROM main.sqlite_schema ORDER BY name").unwrap();
        stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
            .unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap()
    }

    fn seed_preview_run(conn: &Connection) {
        conn.execute_batch(
            "INSERT INTO autopilot_runs(run_id,rule_id,rule_name,rule_hash,event_name,event_ref,dedupe_key,
                fields_json,state,step_count,outcome,created_at,updated_at,gateway_origin)
             VALUES ('fixture','rule','rule','hash','approval_created','event','fixture','{}','settled',1,'completed','now','now',1);
             INSERT INTO autopilot_run_steps(run_id,step_index,step_type,state,idempotency_key,queue_message_id,started_at)
             VALUES ('fixture',0,'delegate','done','step','ap-approval:fixture:0','now');",
        ).unwrap();
    }

    #[test]
    fn approval_queue_schema_startup_fresh_and_upgrade_reopen() {
        let fresh = Connection::open_in_memory().unwrap();
        AutopilotStore::init_schema(&fresh).unwrap();
        let expected = startup_snapshot(&fresh);
        AutopilotStore::init_schema(&fresh).unwrap();
        assert_eq!(startup_snapshot(&fresh), expected);

        let file = tempfile::NamedTempFile::new().unwrap();
        let conn = Connection::open(file.path()).unwrap();
        conn.execute_batch(V186).unwrap();
        conn.execute_batch(QUEUE_SCHEMA).unwrap();
        seed_preview_run(&conn);
        conn.execute_batch("INSERT INTO autopilot_approval_queue VALUES
            ('ap-approval:fixture:0','fixture',0,'step','now','hash','a1','delegate','fixture',NULL,NULL,0);").unwrap();
        AutopilotStore::init_schema(&conn).unwrap();
        drop(conn);
        let conn = Connection::open(file.path()).unwrap();
        AutopilotStore::init_schema(&conn).unwrap();
        assert_eq!(startup_snapshot(&conn), expected);
        assert_eq!(conn.query_row("SELECT outcome FROM autopilot_runs WHERE run_id='fixture'", [],
            |row| row.get::<_, String>(0)).unwrap(), "handoff_unknown");
        assert_eq!(conn.query_row("SELECT claimed FROM autopilot_approval_queue", [], |row| row.get::<_, i64>(0)).unwrap(), 0);
        assert_eq!(conn.query_row("SELECT count(*) FROM autopilot_approval_handoff_owners", [],
            |row| row.get::<_, i64>(0)).unwrap(), 0);
    }

    #[test]
    fn approval_queue_schema_startup_rejects_noncanonical_shapes() {
        for variant in [
            HANDOFF_SCHEMA.to_owned(),
            format!("{QUEUE_SCHEMA}{HANDOFF_SCHEMA}DROP TRIGGER autopilot_approval_queue_immutable;"),
            format!("{QUEUE_SCHEMA}{HANDOFF_SCHEMA}DROP TRIGGER autopilot_approval_handoff_owner_retained;"),
            QUEUE_SCHEMA.replace("CHECK(claimed IN (0,1))", ""),
            format!("{QUEUE_SCHEMA}CREATE INDEX fixture_extra ON autopilot_approval_queue(target);"),
        ] {
            let conn = Connection::open_in_memory().unwrap();
            conn.execute_batch(V186).unwrap();
            seed_preview_run(&conn);
            conn.execute_batch(&variant).unwrap();
            let before = startup_snapshot(&conn);
            assert!(AutopilotStore::init_schema(&conn).is_err());
            assert_eq!(startup_snapshot(&conn), before);
            assert_eq!(conn.query_row("SELECT outcome FROM autopilot_runs WHERE run_id='fixture'", [],
                |row| row.get::<_, String>(0)).unwrap(), "completed");
            assert!(conn.is_autocommit());
        }
    }

    #[test]
    fn approval_queue_schema_startup_rolls_back_failed_migration() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(V186).unwrap();
        seed_preview_run(&conn);
        conn.execute_batch("CREATE TRIGGER fixture_unwritable_step BEFORE UPDATE ON autopilot_run_steps
            BEGIN SELECT RAISE(ABORT, 'fixture step store unavailable'); END;").unwrap();
        let before = startup_snapshot(&conn);
        assert!(AutopilotStore::init_schema(&conn).is_err());
        assert_eq!(startup_snapshot(&conn), before);
        assert_eq!(conn.query_row("SELECT outcome FROM autopilot_runs WHERE run_id='fixture'", [],
            |row| row.get::<_, String>(0)).unwrap(), "completed");
        assert_eq!(conn.query_row("SELECT state FROM autopilot_run_steps WHERE run_id='fixture'", [],
            |row| row.get::<_, String>(0)).unwrap(), "done");
        assert!(conn.is_autocommit());
    }
}
