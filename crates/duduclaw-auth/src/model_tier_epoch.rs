//! One persisted, monotonic authority epoch for model tiers, caps and Owners.
//! Even values are stable; odd values fence a pending config-file publication.
//! A failed/crashed publication stays odd until an authorized tier save succeeds.
//! Database writers advance by two in their own transaction, preserving this
//! fence. Never reset/recreate a missing or corrupt counter at request time.
use rusqlite::Connection;

const KEY: &str = "model_tier_authority_epoch";

pub fn read(conn: &Connection) -> Result<u64, String> {
    let epoch = value(conn)?;
    if epoch % 2 != 0 { return Err("model tier publication pending".into()); }
    Ok(epoch as u64)
}

fn value(conn: &Connection) -> Result<i64, String> {
    let epoch: i64 = conn.query_row("SELECT value FROM auth_meta WHERE key=?1", [KEY], |r| r.get(0))
        .map_err(|_| "model tier authority epoch unavailable")?;
    if epoch < 0 { return Err("model tier authority epoch invalid".into()); }
    Ok(epoch)
}

fn advance(conn: &Connection, amount: i64) -> Result<(), String> {
    if conn.is_autocommit() { return Err("model tier epoch requires a transaction".into()); }
    let next = value(conn)?.checked_add(amount).ok_or("model tier authority epoch exhausted")?;
    let count = conn.execute("UPDATE auth_meta SET value=?1 WHERE key=?2", rusqlite::params![next, KEY])
        .map_err(|_| "model tier authority epoch write failed")?;
    if count != 1 { return Err("model tier authority epoch missing".into()); }
    Ok(())
}

/// For authority mutations without a users/caps/bindings row change (department
/// registry rename/removal). Hold the same transaction through the mutation.
pub fn bump(conn: &Connection) -> Result<(), String> { advance(conn, 2) }

/// Caller holds the config lock and an IMMEDIATE users.db transaction. Commit
/// this fence BEFORE publishing file bytes, then reacquire the DB reservation
/// and recheck caps/actor before publication. Readers deny during that gap.
pub fn begin_config(conn: &Connection) -> Result<(), String> {
    advance(conn, if value(conn)? % 2 == 0 { 1 } else { 2 })
}

/// Only after successful durable publication, with the reservation still held.
pub fn finish_config(conn: &Connection) -> Result<(), String> {
    if value(conn)? % 2 != 1 { return Err("model tier publication fence missing".into()); }
    advance(conn, 1)
}

pub(crate) fn migrate(conn: &Connection) -> Result<(), String> {
    let installed: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger' AND name='model_tier_epoch_users_0')",
        [], |row| row.get(0)).map_err(|e| e.to_string())?;
    if installed {
        // A restart/migration must never reset damaged authority to zero.
        value(conn)?;
    } else {
        conn.execute("INSERT OR IGNORE INTO auth_meta(key,value) VALUES(?1,0)", [KEY])
            .map_err(|e| e.to_string())?;
        value(conn)?;
    }
    // Triggers cover every writer, including raw SQL, cascades, REPLACE and
    // owner role/status/department changes. Abort the mutation on epoch errors.
    for (table, events) in [
        ("users", ["INSERT", "UPDATE OF id, role, status, department", "DELETE"]),
        ("user_agent_bindings", ["INSERT", "UPDATE", "DELETE"]),
        ("model_tier_caps", ["INSERT", "UPDATE", "DELETE"]),
    ] {
        for (index, event) in events.iter().enumerate() {
            conn.execute_batch(&format!(
                "CREATE TRIGGER IF NOT EXISTS model_tier_epoch_{table}_{index} BEFORE {event} ON {table}
                 BEGIN
                   SELECT CASE WHEN NOT EXISTS(SELECT 1 FROM auth_meta WHERE key='{KEY}'
                     AND typeof(value)='integer' AND value>=0 AND value<=9223372036854775805)
                     THEN RAISE(ABORT,'model tier authority epoch unavailable') END;
                   UPDATE auth_meta SET value=value+2 WHERE key='{KEY}';
                 END;"
            )).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AccessLevel, UserContext, UserRole};
    use crate::model_tier_caps::CapScope;

    #[test]
    fn every_cap_owner_and_department_writer_advances_epoch() {
        let (db, _home) = crate::test_support::test_db();
        let user = db.create_user("member@test.invalid", "Member", "test-password-123", UserRole::Employee).unwrap();
        let admin = UserContext::admin_fallback();
        let mut epoch = read(&db.conn()).unwrap();
        macro_rules! changed {
            ($operation:expr) => {{
                $operation.unwrap();
                let next = read(&db.conn()).unwrap();
                assert!(next > epoch, stringify!($operation));
                epoch = next;
            }};
        }
        changed!(db.set_model_tier_cap(&admin, CapScope::User, &user.id, "basic", || Ok(())));
        changed!(db.clear_model_tier_cap(&admin, CapScope::User, &user.id));
        changed!(db.set_department(&user.id, Some("sales")));
        changed!(db.set_model_tier_cap(&admin, CapScope::Department, "sales", "basic", || Ok(())));
        changed!(db.bind_agent(&user.id, "agent", AccessLevel::Owner));
        changed!(db.bind_agent(&user.id, "agent", AccessLevel::Viewer));
        changed!(db.unbind_agent(&user.id, "agent"));
        changed!(db.rename_department(&admin, "sales", "support"));
        changed!(db.clear_model_tier_cap(&admin, CapScope::Department, "support"));
        changed!(db.with_department_removal("support", || Ok(())));
        // Empty department renames still invalidate outstanding permits.
        changed!(db.rename_department(&admin, "empty", "renamed"));
        changed!(db.conn().execute("UPDATE users SET role='manager' WHERE id=?1", [&user.id]));
        changed!(db.conn().execute("UPDATE users SET status='suspended' WHERE id=?1", [&user.id]));
        changed!(db.conn().execute("DELETE FROM users WHERE id=?1", [&user.id]));
        assert_eq!(read(&db.conn()).unwrap(), epoch);
    }

    #[test]
    fn epoch_and_row_mutation_commit_or_rollback_together() {
        let (db, home) = crate::test_support::test_db();
        let conn = Connection::open(home.path()).unwrap();
        let before = read(&conn).unwrap();
        for commit in [false, true] {
            let tx = conn.unchecked_transaction().unwrap();
            tx.execute("INSERT INTO model_tier_caps VALUES('department','sales','basic','system','now')", []).unwrap();
            assert!(read(&tx).unwrap() > before);
            assert_eq!(read(&db.conn()).unwrap(), before);
            if commit { tx.commit().unwrap(); } else { tx.rollback().unwrap(); }
        }
        assert!(read(&db.conn()).unwrap() > before);
    }

    #[test]
    fn missing_corrupt_or_exhausted_epoch_refuses_writers() {
        for value in [None, Some("-1"), Some("'invalid'"), Some("9223372036854775807")] {
            let (db, _home) = crate::test_support::test_db();
            let conn = db.conn();
            match value {
                Some(value) => conn.execute_batch(&format!("UPDATE auth_meta SET value={value} WHERE key='{KEY}'")).unwrap(),
                None => { conn.execute("DELETE FROM auth_meta WHERE key=?1", [KEY]).unwrap(); }
            }
            assert!(conn.execute("INSERT INTO model_tier_caps VALUES('department','sales','basic','system','now')", []).is_err());
            let rows: i64 = conn.query_row("SELECT COUNT(*) FROM model_tier_caps", [], |r| r.get(0)).unwrap();
            assert_eq!(rows, 0);
            if value != Some("9223372036854775807") {
                assert!(migrate(&conn).is_err(), "migration must not reset damaged authority");
            }
        }
    }

    #[test]
    fn pending_publication_survives_reopen_and_only_success_releases_it() {
        let (_db, home) = crate::test_support::test_db();
        {
            let conn = Connection::open(home.path()).unwrap();
            let tx = conn.unchecked_transaction().unwrap();
            begin_config(&tx).unwrap();
            tx.commit().unwrap();
        }
        let conn = Connection::open(home.path()).unwrap();
        assert!(read(&conn).is_err());
        let pending = value(&conn).unwrap();
        let tx = conn.unchecked_transaction().unwrap();
        tx.execute("INSERT INTO model_tier_caps VALUES('department','sales','basic','system','now')", []).unwrap();
        assert!(value(&tx).unwrap() > pending);
        assert!(read(&tx).is_err());
        finish_config(&tx).unwrap();
        tx.rollback().unwrap();
        assert!(read(&conn).is_err());
        let tx = conn.unchecked_transaction().unwrap();
        begin_config(&tx).unwrap();
        finish_config(&tx).unwrap();
        tx.commit().unwrap();
        assert!(read(&conn).unwrap() > pending as u64);
    }
}
