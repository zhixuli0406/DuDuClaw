//! Offline receipt capacity grants. Grants change admission capacity in the
//! existing journal without removing any event or modifying execution state.

use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering};

use duduclaw_core::private_sqlite::{self, Access};
use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior, params, types::ValueRef,
};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{DATABASE, MAX_OPEN_RECEIPTS};
use crate::channel_routes::{fingerprint, valid_digest};

pub(super) const LIMITS: Limits = Limits {
    block: 262_144,
    max_grants: 7,
};
const BYTES_PER_SLOT: u64 = 4096;
const FREE_SPACE_RESERVE: u64 = 64 * 1024 * 1024;

const STATE_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS control_receipt_capacity_grant (
    revision INTEGER PRIMARY KEY CHECK(revision BETWEEN 1 AND 7),
    confirmation TEXT NOT NULL UNIQUE CHECK(length(confirmation) = 64),
    applied_at INTEGER NOT NULL
)";

#[derive(Clone, Copy)]
pub(super) struct Limits {
    block: i64,
    max_grants: i64,
}

impl Limits {
    fn total(self, revision: i64) -> i64 {
        self.block * (revision + 1)
    }
}

#[derive(Debug, Serialize)]
pub(super) struct Usage {
    pub(super) receipts: i64,
    pub(super) unresolved: i64,
}

fn capacity_table_exists(conn: &Connection) -> Result<bool, String> {
    let kind: Option<String> = conn
        .query_row(
            "SELECT type FROM sqlite_schema WHERE name='control_receipt_capacity_grant'",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(|_| "control receipt capacity state is unreadable")?;
    match kind.as_deref() {
        None => Ok(false),
        Some("table") => Ok(true),
        _ => Err("control receipt capacity state is invalid".into()),
    }
}

pub(super) fn usage(conn: &Connection) -> rusqlite::Result<Usage> {
    conn.query_row(
        "SELECT (SELECT count(*) FROM control_receipt),
                (SELECT count(*) FROM control_receipt WHERE state IN
                    ('retryable', 'executing', 'notification_unconfirmed'))",
        [],
        |row| {
            Ok(Usage {
                receipts: row.get(0)?,
                unresolved: row.get(1)?,
            })
        },
    )
}

#[derive(Serialize)]
struct Grant {
    revision: i64,
    confirmation: String,
    applied_at: i64,
}

fn grants(conn: &Connection, limits: Limits) -> Result<Vec<Grant>, String> {
    let unavailable = |_| "control receipt capacity state is unreadable";
    if !capacity_table_exists(conn)? {
        return Ok(Vec::new());
    }
    let mut query = conn.prepare(
        "SELECT revision, confirmation, applied_at FROM control_receipt_capacity_grant ORDER BY revision LIMIT ?1",
    ).map_err(unavailable)?;
    let rows = query
        .query_map([limits.max_grants + 1], |row| {
            Ok(Grant {
                revision: row.get(0)?,
                confirmation: row.get(1)?,
                applied_at: row.get(2)?,
            })
        })
        .map_err(unavailable)?;
    let mut history = Vec::new();
    for row in rows {
        let row = row.map_err(unavailable)?;
        if row.revision != history.len() as i64 + 1
            || row.revision > limits.max_grants
            || !valid_digest(&row.confirmation)
            || row.applied_at < 0
        {
            return Err("control receipt capacity state is invalid".into());
        }
        history.push(row);
    }
    if history.is_empty() {
        return Err("control receipt capacity grants are missing".into());
    }
    Ok(history)
}

pub(super) fn limit(conn: &Connection, limits: Limits) -> Result<i64, String> {
    Ok(limits.total(grants(conn, limits)?.len() as i64))
}

/// The existing 503 response is preserved. The local diagnostic distinguishes
/// a full lifetime journal from work the operator can reconcile.
pub(super) fn report_pressure(usage: Usage, limit: i64, limits: Limits) {
    static TOTAL_NOTICE: AtomicI64 = AtomicI64::new(0);
    static UNRESOLVED_NOTICE: AtomicI64 = AtomicI64::new(0);
    let now = chrono::Utc::now().timestamp();
    let due = |notice: &AtomicI64| {
        notice
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |last| {
                (now.saturating_sub(last) >= 60).then_some(now)
            })
            .is_ok()
    };
    if usage.receipts >= limit && due(&TOTAL_NOTICE) {
        if limit == limits.total(limits.max_grants) {
            tracing::warn!(
                receipts = usage.receipts,
                limit,
                "Control receipt journal reached the supported maximum. Existing receipts remain available for deduplication; contact the gateway administrator"
            );
        } else {
            tracing::warn!(
                receipts = usage.receipts,
                limit,
                "Control receipt journal is full. Run duduclaw route-upgrade control-receipt-capacity to inspect usage, then stop the gateway and use --preview to review expansion"
            );
        }
    }
    if usage.unresolved >= MAX_OPEN_RECEIPTS && due(&UNRESOLVED_NOTICE) {
        tracing::warn!(
            unresolved = usage.unresolved,
            limit = MAX_OPEN_RECEIPTS,
            "Control receipt unresolved limit reached. Inspect control-receipts and reconcile outstanding events"
        );
    }
}

#[derive(Serialize)]
struct Plan {
    next_revision: i64,
    next_limit: i64,
    additional_slots: i64,
    required_free_bytes: u64,
    confirmation: String,
}

fn inspect_sqlite(home: &Path, access: Access) -> Result<Connection, String> {
    let conn = private_sqlite::open(home, DATABASE, access)
        .map_err(|_| "cannot open private control receipt journal")?
        .ok_or("control receipt journal has not been initialized")?;
    conn.busy_timeout(std::time::Duration::from_secs(2))
        .map_err(|_| "cannot configure control receipt journal")?;
    Ok(conn)
}

/// Hash the exact logical snapshot in row order without buffering events in
/// memory. SQLite writes are excluded by the caller's snapshot transaction.
fn snapshot_digest(conn: &Connection) -> Result<String, String> {
    let unavailable = |_| "cannot verify control receipt snapshot";
    let has_event_key: bool = conn.query_row(
        "SELECT (SELECT count(*) FROM pragma_table_info('control_receipt') WHERE pk>0)=1
           AND EXISTS(SELECT 1 FROM pragma_table_info('control_receipt') WHERE name='event' AND pk=1)
           AND EXISTS(SELECT 1 FROM pragma_index_list('control_receipt') WHERE origin='pk' AND [unique]=1 AND partial=0)",
        [], |row| row.get(0),
    ).map_err(unavailable)?;
    if !has_event_key {
        return Err("control receipt journal is missing its event deduplication key".into());
    }
    let mut hasher = Sha256::new();
    let mut schema = conn
        .prepare(
            "SELECT type, name, coalesce(sql,'') FROM sqlite_schema
         WHERE tbl_name='control_receipt' ORDER BY type,name",
        )
        .map_err(unavailable)?;
    let mut definitions = schema.query([]).map_err(unavailable)?;
    while let Some(definition) = definitions.next().map_err(unavailable)? {
        for idx in 0..3 {
            let field: String = definition.get(idx).map_err(unavailable)?;
            hasher.update((field.len() as u64).to_be_bytes());
            hasher.update(field.as_bytes());
        }
    }
    hasher.update(b"\x00columns");
    let mut stmt = conn
        .prepare("SELECT rowid, * FROM control_receipt ORDER BY rowid")
        .map_err(unavailable)?;
    let columns = stmt.column_count();
    hasher.update((columns as u64).to_be_bytes());
    for idx in 0..columns {
        let name = stmt.column_name(idx).map_err(unavailable)?.as_bytes();
        hasher.update((name.len() as u64).to_be_bytes());
        hasher.update(name);
    }
    hasher.update(b"\x00rows");
    let mut rows = stmt.query([]).map_err(unavailable)?;
    while let Some(row) = rows.next().map_err(unavailable)? {
        for idx in 0..columns {
            match row.get_ref(idx).map_err(unavailable)? {
                ValueRef::Null => hasher.update([0]),
                ValueRef::Integer(value) => {
                    hasher.update([1]);
                    hasher.update(value.to_be_bytes());
                }
                ValueRef::Text(value) if value.len() <= 512 => {
                    hasher.update([2]);
                    hasher.update((value.len() as u64).to_be_bytes());
                    hasher.update(value);
                }
                _ => return Err("unexpected value in control receipt snapshot".into()),
            }
        }
    }
    Ok(hex::encode(hasher.finalize()))
}

fn plan(
    conn: &Connection,
    home: &Path,
    history: &[Grant],
    usage: &Usage,
    limits: Limits,
) -> Result<Option<Plan>, String> {
    let current = history.len() as i64;
    if current >= limits.max_grants {
        return Ok(None);
    }
    let next_revision = current + 1;
    let next_limit = limits.total(next_revision);
    let remaining = (next_limit - usage.receipts).max(0) as u64;
    let required_free_bytes = FREE_SPACE_RESERVE + remaining * BYTES_PER_SLOT;
    let canonical = home
        .canonicalize()
        .map_err(|_| "cannot resolve control receipt home")?;
    let confirmation = fingerprint(&(
        "control-receipt-capacity-v1",
        canonical.as_os_str().as_encoded_bytes(),
        history,
        usage,
        next_revision,
        next_limit,
        required_free_bytes,
        snapshot_digest(conn)?,
    ))?;
    Ok(Some(Plan {
        next_revision,
        next_limit,
        additional_slots: limits.block,
        required_free_bytes,
        confirmation,
    }))
}

fn acquire_offline_home(home: &Path) -> Result<(), String> {
    if duduclaw_core::gateway_instance::held(home) {
        return Err(
            "stop the gateway before preparing or applying a control receipt capacity grant".into(),
        );
    }
    duduclaw_core::gateway_instance::acquire_for_restore(home)
}

pub(in crate::channel_routes) fn preview(
    home: &Path,
    include_plan: bool,
) -> Result<serde_json::Value, String> {
    let home = home
        .canonicalize()
        .map_err(|_| "cannot resolve control receipt home")?;
    // A full digest streams all receipt rows. Keep this work out of the live
    // acknowledgement window. The monitor command only reads aggregate usage.
    if include_plan {
        acquire_offline_home(&home)?;
    }
    let mut conn = inspect_sqlite(&home, Access::ReadOnly)?;
    let tx = conn
        .transaction()
        .map_err(|_| "cannot snapshot control receipt journal")?;
    let history = grants(&tx, LIMITS)?;
    let count = usage(&tx).map_err(|_| "cannot count control receipts")?;
    let current = LIMITS.total(history.len() as i64);
    let proposal = if include_plan {
        plan(&tx, &home, &history, &count, LIMITS)?
    } else {
        None
    };
    let free = fs2::available_space(&home).map_err(|_| "cannot read control receipt disk space")?;
    let enough_space = proposal
        .as_ref()
        .map(|plan| free >= plan.required_free_bytes);
    Ok(serde_json::json!({
        "current_limit": current,
        "maximum_limit": LIMITS.total(LIMITS.max_grants),
        "can_extend": history.len() < LIMITS.max_grants as usize,
        "receipts": count.receipts,
        "remaining_slots": (current - count.receipts).max(0),
        "at_total_limit": count.receipts >= current,
        "unresolved": count.unresolved,
        "unresolved_limit": MAX_OPEN_RECEIPTS,
        "at_unresolved_limit": count.unresolved >= MAX_OPEN_RECEIPTS,
        "available_disk_bytes": free,
        "enough_space_to_extend": enough_space,
        "proposal": proposal,
        "last_applied": history.last(),
    }))
}

fn apply(
    tx: &Transaction<'_>,
    home: &Path,
    confirm: &str,
    available_bytes: impl FnOnce() -> Result<u64, String>,
    limits: Limits,
) -> Result<serde_json::Value, String> {
    let history = grants(tx, limits)?;
    let revision = history.len() as i64;
    if let Some(old) = history.iter().find(|grant| grant.confirmation == confirm) {
        return Ok(serde_json::json!({
            "state": if old.revision == revision { "already_applied" } else { "superseded" },
            "current_limit": limits.total(revision),
            "applied_limit": limits.total(old.revision),
            "applied_revision": old.revision,
        }));
    }
    let count = usage(tx).map_err(|_| "cannot count control receipts")?;
    let next = plan(tx, home, &history, &count, limits)?
        .ok_or("maximum supported control receipt capacity reached")?;
    if next.confirmation != confirm {
        return Err(
            "control receipt journal changed or confirmation does not match; preview again".into(),
        );
    }
    if available_bytes()? < next.required_free_bytes {
        return Err(format!(
            "control receipt expansion requires at least {} available bytes on the data volume",
            next.required_free_bytes
        ));
    }
    tx.execute_batch(STATE_SCHEMA)
        .map_err(|_| "cannot initialize control receipt capacity state")?;
    tx.execute(
        "INSERT INTO control_receipt_capacity_grant(revision, confirmation, applied_at) VALUES (?1, ?2, unixepoch())",
        params![next.next_revision, confirm],
    ).map_err(|_| "cannot record control receipt capacity grant")?;
    Ok(serde_json::json!({
        "state": "applied",
        "current_limit": next.next_limit,
        "applied_limit": next.next_limit,
        "applied_revision": next.next_revision,
    }))
}

pub(in crate::channel_routes) fn extend(
    home: &Path,
    confirm: &str,
) -> Result<serde_json::Value, String> {
    if !valid_digest(confirm) {
        return Err("invalid control receipt capacity confirmation digest".into());
    }
    let home = home
        .canonicalize()
        .map_err(|_| "cannot resolve control receipt home")?;
    // The same process-lifetime lock used for the offline preview also
    // excludes a gateway startup throughout commit and response construction.
    acquire_offline_home(&home)?;
    let mut conn = inspect_sqlite(&home, Access::ReadWrite)?;
    conn.set_db_config(
        rusqlite::config::DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER,
        false,
    )
    .map_err(|_| "cannot disable triggers for control receipt capacity writes")?;
    conn.pragma_update(None, "synchronous", "FULL")
        .map_err(|_| "cannot require durable control receipt capacity writes")?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| "cannot lock control receipt journal")?;
    let result = apply(
        &tx,
        &home,
        confirm,
        || fs2::available_space(&home).map_err(|_| "cannot read control receipt disk space".into()),
        LIMITS,
    )?;
    tx.commit().map_err(
        |_| "control receipt capacity commit unconfirmed; check capacity or retry the same digest",
    )?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel_routes::control_receipts::{Claim, claim, open};

    const SMALL: Limits = Limits {
        block: 2,
        max_grants: 2,
    };

    fn candidate(conn: &Connection, home: &Path) -> Plan {
        plan(
            conn,
            home,
            &grants(conn, SMALL).unwrap(),
            &usage(conn).unwrap(),
            SMALL,
        )
        .unwrap()
        .unwrap()
    }

    fn fixture() -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        let conn = private_sqlite::open(home.path(), DATABASE, Access::Create)
            .unwrap()
            .unwrap();
        // Original on-disk layout, before either capacity grants or ACK columns.
        conn.execute_batch(
            "CREATE TABLE control_receipt (
                event TEXT PRIMARY KEY, conversation TEXT NOT NULL, channel TEXT NOT NULL,
                state TEXT NOT NULL CHECK(state IN
                    ('executing','finished','notification_unconfirmed','retryable','reconciled')),
                executor TEXT NOT NULL, actor TEXT NOT NULL, updated_at INTEGER NOT NULL
            );
            INSERT INTO control_receipt VALUES
                ('done', 'older', 'teams', 'finished', 'old-executor', 'old-actor', 10),
                ('pending', 'blocked', 'teams', 'executing', 'pending-executor', 'human', 11);",
        )
        .unwrap();
        home
    }

    fn new_claim(home: &Path, event: &str, conversation: &str, actor: &str) -> Result<Claim, ()> {
        claim(
            home,
            event,
            conversation,
            "teams",
            "new-executor",
            actor,
            "decision",
            SMALL,
        )
    }

    fn tx(conn: &mut Connection) -> Transaction<'_> {
        conn.transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap()
    }

    #[test]
    fn rm246_receipt_capacity_full_journal_reopens_without_losing_deduplication() {
        let home = fixture();
        let home = home.path();
        let original = inspect_sqlite(home, Access::ReadOnly).unwrap();
        assert_eq!(limit(&original, SMALL).unwrap(), 2);
        assert_eq!(usage(&original).unwrap().unresolved, 1);
        assert_eq!(candidate(&original, home).next_limit, 4);
        assert!(!capacity_table_exists(&original).unwrap());
        drop(original);

        assert!(new_claim(home, "new", "other", "human").is_err());
        assert!(matches!(
            new_claim(home, "done", "older", "old-actor"),
            Ok(Claim::Duplicate)
        ));
        assert!(new_claim(home, "done", "older", "wrong").is_err());
        assert!(matches!(
            new_claim(home, "pending", "blocked", "human"),
            Ok(Claim::InFlight)
        ));

        let mut conn = open(home).unwrap();
        let before = snapshot_digest(&conn).unwrap();
        let first = candidate(&conn, home);
        let issuing = tx(&mut conn);
        let result = apply(&issuing, home, &first.confirmation, || Ok(u64::MAX), SMALL).unwrap();
        assert_eq!(result["state"], "applied");
        assert_eq!(result["current_limit"], 4);
        assert_eq!(snapshot_digest(&issuing).unwrap(), before);
        issuing.commit().unwrap();
        drop(conn);

        let mut reopened = open(home).unwrap();
        assert_eq!(limit(&reopened, SMALL).unwrap(), 4);
        assert_eq!(snapshot_digest(&reopened).unwrap(), before);
        assert!(matches!(
            new_claim(home, "new", "other", "human"),
            Ok(Claim::Execute)
        ));
        assert!(matches!(
            new_claim(home, "done", "older", "old-actor"),
            Ok(Claim::Duplicate)
        ));
        assert!(matches!(
            new_claim(home, "pending", "blocked", "human"),
            Ok(Claim::InFlight)
        ));
        assert!(new_claim(home, "wait", "blocked", "human").is_err());
        assert!(new_claim(home, "full-again", "another", "human").is_err());
        assert_eq!(usage(&reopened).unwrap().unresolved, 3);

        let second = candidate(&reopened, home);
        let retry = tx(&mut reopened);
        let result = apply(
            &retry,
            home,
            &first.confirmation,
            || panic!("already granted"),
            SMALL,
        )
        .unwrap();
        assert_eq!(result["state"], "already_applied");
        retry.commit().unwrap();
        let issuing = tx(&mut reopened);
        apply(&issuing, home, &second.confirmation, || Ok(u64::MAX), SMALL).unwrap();
        issuing.commit().unwrap();
        assert_eq!(limit(&reopened, SMALL).unwrap(), 6);
        assert!(
            plan(
                &reopened,
                home,
                &grants(&reopened, SMALL).unwrap(),
                &usage(&reopened).unwrap(),
                SMALL
            )
            .unwrap()
            .is_none()
        );
        let old = tx(&mut reopened);
        let result = apply(
            &old,
            home,
            &first.confirmation,
            || panic!("historical receipt"),
            SMALL,
        )
        .unwrap();
        assert_eq!(result["state"], "superseded");
        assert_eq!(result["current_limit"], 6);
        assert_eq!(result["applied_limit"], 4);
    }

    #[test]
    fn rm246_receipt_capacity_rejects_stale_plan_and_rolls_back_uncommitted_grant() {
        let first_home = fixture();
        let home = first_home.path();
        let other_home = fixture();
        let mut conn = open(home).unwrap();
        let first = candidate(&conn, home);
        assert_ne!(
            first.confirmation,
            candidate(&conn, other_home.path()).confirmation
        );

        conn.execute(
            "UPDATE control_receipt SET executor='changed' WHERE event='pending'",
            [],
        )
        .unwrap();
        let stale = tx(&mut conn);
        assert!(
            apply(
                &stale,
                home,
                &first.confirmation,
                || panic!("stale digest"),
                SMALL
            )
            .is_err()
        );
        drop(stale);
        assert!(!capacity_table_exists(&conn).unwrap());

        let second = candidate(&conn, home);
        let denied = tx(&mut conn);
        assert!(
            apply(
                &denied,
                home,
                &second.confirmation,
                || Ok(second.required_free_bytes - 1),
                SMALL
            )
            .is_err()
        );
        assert!(!capacity_table_exists(&denied).unwrap());
        drop(denied);

        let interrupted = tx(&mut conn);
        apply(
            &interrupted,
            home,
            &second.confirmation,
            || Ok(second.required_free_bytes),
            SMALL,
        )
        .unwrap();
        assert_eq!(limit(&interrupted, SMALL).unwrap(), 4);
        // SQLite must roll back both the newly created table and the grant.
        drop(interrupted);
        drop(conn);
        let mut reopened = open(home).unwrap();
        assert!(!capacity_table_exists(&reopened).unwrap());
        assert_eq!(limit(&reopened, SMALL).unwrap(), 2);
        let retried = tx(&mut reopened);
        apply(&retried, home, &second.confirmation, || Ok(u64::MAX), SMALL).unwrap();
        retried.commit().unwrap();
        assert_eq!(limit(&reopened, SMALL).unwrap(), 4);
    }

    #[test]
    fn rm246_receipt_capacity_corrupt_ledger_and_live_writer_are_refused() {
        let home = fixture();
        let home = home.path();
        let mut conn = open(home).unwrap();
        let grant = candidate(&conn, home);

        let writer = tx(&mut conn);
        let mut competing = open(home).unwrap();
        competing.busy_timeout(std::time::Duration::ZERO).unwrap();
        assert!(
            competing
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .is_err()
        );
        drop(writer);
        drop(competing);

        duduclaw_core::gateway_instance::acquire(home).unwrap();
        assert!(preview(home, true).is_err());
        assert!(extend(home, &grant.confirmation).is_err());
        let live_status = preview(home, false).unwrap();
        assert!(live_status["proposal"].is_null());
        assert_eq!(live_status["receipts"], 2);

        conn.execute_batch(STATE_SCHEMA).unwrap();
        conn.execute(
            "INSERT INTO control_receipt_capacity_grant VALUES (2,?1,1)",
            [&grant.confirmation],
        )
        .unwrap();
        assert!(limit(&conn, SMALL).is_err());
        assert!(new_claim(home, "new", "another", "human").is_err());
        assert!(matches!(
            new_claim(home, "done", "older", "old-actor"),
            Ok(Claim::Duplicate)
        ));
    }
}
