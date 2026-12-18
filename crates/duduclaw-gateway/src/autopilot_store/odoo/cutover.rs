//! A migrated database without complete history cannot date its old events
//! with the gateway clock. Witness a version on the same Odoo row after upgrade.
//! Only a strict successor can enter normal admission and still needs both ACLs.
use super::*;

pub(super) const DDL: &str =
    include_str!("../../../../duduclaw-import/src/autopilot-odoo-cutover-v189.sql");
const MODE: &str = "SELECT boundary FROM autopilot_odoo_cutover WHERE scope=''";
const INSTALL: &str = "INSERT INTO autopilot_odoo_cutover(scope,boundary) VALUES('',?1)";
const WITNESS: &str = "INSERT INTO autopilot_odoo_cutover(scope,boundary) VALUES(?1,?2)";
const FLOOR: &str = "SELECT boundary FROM autopilot_odoo_cutover WHERE scope=?1";

pub(super) fn install(tx: &Connection, legacy: bool) -> Result<(), String> {
    tx.execute_batch(DDL).map_err(|_| STORE)?;
    tx.execute(INSTALL, [legacy]).map_err(|_| STORE)?;
    Ok(())
}

pub(super) fn required(tx: &Connection) -> Result<bool, String> {
    match tx.query_row(MODE, [], |r| r.get::<_, i64>(0)) {
        Ok(0) => Ok(false),
        Ok(1) => Ok(true),
        _ => Err(STORE.into()),
    }
}

fn seconds(raw: &str) -> Result<i64, String> {
    let fmt = "%Y-%m-%d %H:%M:%S";
    let date = chrono::NaiveDateTime::parse_from_str(raw, fmt).map_err(|_| STORE)?;
    let time = date.and_utc().timestamp();
    if time <= 0 || date.format(fmt).to_string() != raw {
        return Err(STORE.into());
    }
    Ok(time)
}

fn scope(database: &str, model: &str, id: i64) -> String {
    // Never key by a rotating credential, rule, user or company membership.
    payload_hash(&json!(["odoo-cutover-v1", database, model, id]))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Decision {
    Admit,
    ObserveOnly,
    Reject,
}

pub(super) fn classify(
    tx: &Connection,
    database: &str,
    model: &str,
    id: i64,
    version: &str,
    polled: bool,
) -> Result<Decision, String> {
    let key = scope(database, model, id);
    let at = seconds(version)?;
    let floor: Option<i64> = tx
        .query_row(FLOOR, [&key], |r| r.get(0))
        .optional()
        .map_err(|_| STORE)?;
    match floor {
        Some(bound) if bound > 0 && at > bound => Ok(Decision::Admit),
        Some(_) => Ok(Decision::Reject),
        None if polled => {
            // Only the checked private scan can supply this branch. The
            // observed version and its cursor commit in the same transaction.
            tx.execute(WITNESS, params![key, at]).map_err(|_| STORE)?;
            Ok(Decision::Reject)
        }
        None => Ok(Decision::ObserveOnly),
    }
}

// Called only with write_date from the authenticated company read. Never
// install a sender timestamp, even if a webhook races the first scan.
pub(crate) fn observe(
    home: &Path,
    source: &Source,
    model: &str,
    id: i64,
    trusted_write: &str,
) -> Result<(), String> {
    let (section, database) = Source::replay_namespace(home).ok_or(STORE)?;
    if source.polled() || !source.matches_section(&section) {
        return Err(STORE.into());
    }
    let at = seconds(trusted_write)?;
    let key = scope(&database, model, id);
    let db = open(home)?;
    in_immediate_tx(&db, "observe Odoo cutover", |tx| {
        ensure_schema(tx)?;
        if !required(tx)? {
            return Err(STORE.into());
        }
        let exists = tx
            .query_row(FLOOR, [&key], |r| r.get::<_, i64>(0))
            .optional()
            .map_err(|_| STORE)?;
        if exists.is_none() {
            tx.execute(WITNESS, params![key, at]).map_err(|_| STORE)?;
        }
        if !duduclaw_core::gateway_instance::held(home) || !source.current(home) {
            return Err(STORE.into());
        }
        Ok(())
    })
}
