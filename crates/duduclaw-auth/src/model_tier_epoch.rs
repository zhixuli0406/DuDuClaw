//! Persisted model-tier authority: a random incarnation plus a monotonic counter.
//! Even counters are stable; odd counters fence config publication. A lost fence
//! can only be cleared by an audited administrator reset to a NEW incarnation.
use ring::rand::{SecureRandom, SystemRandom};
use rusqlite::{params, Connection};

// Keep the counter's existing storage location for upgrade compatibility.
const KEY: &str = "model_tier_authority_epoch";
pub const RESET_ACTION: &str = "model_tiers.authority.reset";
pub const RECOVERY_CODE: &str = "model_tier_authority_recovery_required";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorityEpoch {
    pub incarnation: String,
    pub counter: u64,
}

/// Only begin_config can mint a publication fence; it is not persisted/rebuilt
/// after a crash. Holding the config lock through finish prevents reset races.
pub struct ConfigFence(AuthorityEpoch);

fn new_incarnation() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    SystemRandom::new().fill(&mut bytes).map_err(|_| "model tier randomness unavailable")?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

pub fn read(conn: &Connection) -> Result<AuthorityEpoch, String> {
    let epoch = value(conn)?;
    if epoch.counter % 2 != 0 { return Err(RECOVERY_CODE.into()); }
    Ok(epoch)
}

fn value(conn: &Connection) -> Result<AuthorityEpoch, String> {
    // One statement reads both parts from the same SQLite snapshot. Incarnation
    // uses TEXT affinity, never auth_meta's INTEGER affinity (all-digit hex IDs).
    let (incarnation, counter): (String, i64) = conn.query_row(
        "SELECT a.incarnation, m.value FROM model_tier_authority a CROSS JOIN auth_meta m
         WHERE a.singleton=1 AND m.key=?1", [KEY], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(|_| RECOVERY_CODE)?;
    if incarnation.len() != 32 || !incarnation.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        || counter < 0 { return Err(RECOVERY_CODE.into()); }
    Ok(AuthorityEpoch { incarnation, counter: counter as u64 })
}

fn advance(conn: &Connection, amount: u64) -> Result<AuthorityEpoch, String> {
    if conn.is_autocommit() { return Err("model tier epoch requires a transaction".into()); }
    let mut epoch = value(conn)?;
    let next = epoch.counter.checked_add(amount).filter(|next| *next <= i64::MAX as u64)
        .ok_or(RECOVERY_CODE)?;
    let count = conn.execute("UPDATE auth_meta SET value=?1 WHERE key=?2", params![next as i64, KEY])
        .map_err(|_| RECOVERY_CODE)?;
    if count != 1 { return Err(RECOVERY_CODE.into()); }
    epoch.counter = next;
    Ok(epoch)
}

/// Reserve an extra step when publication is pending, so finish cannot overflow.
pub fn bump(conn: &Connection) -> Result<(), String> {
    let counter = value(conn)?.counter;
    let limit = i64::MAX as u64 - 2 - counter % 2;
    if counter > limit { return Err(RECOVERY_CODE.into()); }
    advance(conn, 2).map(|_| ())
}

/// Caller holds the config lock and an IMMEDIATE users.db transaction. Commit
/// this fence BEFORE publishing bytes, then reacquire the reservation and
/// recheck caps/actor. Never retry a stuck fence; only reset may recover it.
pub fn begin_config(conn: &Connection) -> Result<ConfigFence, String> {
    let epoch = read(conn)?;
    if epoch.counter > i64::MAX as u64 - 2 { return Err(RECOVERY_CODE.into()); }
    advance(conn, 1).map(ConfigFence)
}

/// Complete only the live publication that owns this fence. Cap/Owner writers
/// may have advanced the counter by two while the DB reservation was released.
pub fn finish_config(conn: &Connection, fence: ConfigFence) -> Result<(), String> {
    let epoch = value(conn)?;
    if epoch.incarnation != fence.0.incarnation || epoch.counter < fence.0.counter || epoch.counter % 2 != 1 {
        return Err(RECOVERY_CODE.into());
    }
    advance(conn, 1).map(|_| ())
}

/// Gateway-only recovery entry: caller holds the config lock and IMMEDIATE DB
/// transaction, checks AI-session provenance, and commits only on success.
/// Recheck the live Dashboard Admin on THIS connection; audit and state share
/// a savepoint so even a caller that catches an error cannot commit half a reset.
pub fn reset_in_transaction(conn: &mut Connection, actor: &crate::UserContext) -> Result<AuthorityEpoch, crate::model_tier_caps::CapError> {
    use crate::model_tier_caps::{require_cap_admin, CapError};
    if conn.is_autocommit() { return Err(CapError::Unreadable); }
    if actor.origin != crate::acl::ContextOrigin::DashboardSession || !actor.is_admin() || actor.user_id == "system" {
        return Err(CapError::Permission);
    }
    require_cap_admin(conn, actor)?;
    let old = value(conn).ok();
    // Preserve/check the previous ID even if its counter is corrupt.
    let old_incarnation: Option<String> = conn.query_row(
        "SELECT incarnation FROM model_tier_authority WHERE singleton=1", [], |row| row.get(0)).ok();
    let incarnation = new_incarnation().map_err(|_| CapError::Unreadable)?;
    if old_incarnation.as_ref() == Some(&incarnation) { return Err(CapError::Unreadable); }
    let savepoint = rusqlite::Savepoint::new(conn).map_err(|_| CapError::Unreadable)?;
    savepoint.execute_batch("CREATE TABLE IF NOT EXISTS model_tier_authority (
        singleton INTEGER PRIMARY KEY CHECK(singleton=1), incarnation TEXT NOT NULL);")
        .map_err(|_| CapError::Unreadable)?;
    savepoint.execute("INSERT INTO model_tier_authority(singleton,incarnation) VALUES(1,?1)
        ON CONFLICT(singleton) DO UPDATE SET incarnation=excluded.incarnation", [&incarnation])
        .map_err(|_| CapError::Unreadable)?;
    savepoint.execute("INSERT INTO auth_meta(key,value) VALUES(?1,0)
        ON CONFLICT(key) DO UPDATE SET value=0", [KEY]).map_err(|_| CapError::Unreadable)?;
    let detail = serde_json::json!({"previous_incarnation":old_incarnation.filter(|id| id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit())),
        "previous_counter":old.as_ref().map(|e| e.counter), "incarnation":incarnation, "counter":0}).to_string();
    savepoint.execute("INSERT INTO auth_audit_log(user_id,action,target,detail,ip,timestamp)
        VALUES(?1,?2,'model_tier_authority',?3,NULL,?4)",
        params![actor.user_id, RESET_ACTION, detail, chrono::Utc::now().to_rfc3339()])
        .map_err(|_| CapError::Unreadable)?;
    savepoint.commit().map_err(|_| CapError::Unreadable)?;
    Ok(AuthorityEpoch { incarnation, counter: 0 })
}

pub(crate) fn migrate(conn: &Connection) -> Result<(), String> {
    let installed: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger' AND name='model_tier_epoch_users_0')",
        [], |row| row.get(0)).map_err(|e| e.to_string())?;
    let incarnation_installed: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='model_tier_authority')
         OR EXISTS(SELECT 1 FROM auth_meta WHERE key='model_tier_authority_version')",
        [], |row| row.get(0)).map_err(|e| e.to_string())?;
    if !incarnation_installed {
        conn.execute_batch("CREATE TABLE model_tier_authority (
            singleton INTEGER PRIMARY KEY CHECK(singleton=1), incarnation TEXT NOT NULL);")
            .map_err(|e| e.to_string())?;
        conn.execute("INSERT INTO model_tier_authority VALUES(1,?1)", [new_incarnation()?])
            .map_err(|e| e.to_string())?;
        if !installed {
            conn.execute("INSERT OR IGNORE INTO auth_meta(key,value) VALUES(?1,0)", [KEY])
                .map_err(|e| e.to_string())?;
        }
    }
    conn.execute("INSERT OR IGNORE INTO auth_meta(key,value) VALUES('model_tier_authority_version',1)", [])
        .map_err(|e| e.to_string())?;
    // Never repair missing/corrupt state on reopen. Startup must still allow
    // dashboard authentication and the protected recovery RPC.
    for (table, events) in [
        ("users", ["INSERT", "UPDATE OF id, role, status, department", "DELETE"]),
        ("user_agent_bindings", ["INSERT", "UPDATE", "DELETE"]),
        ("model_tier_caps", ["INSERT", "UPDATE", "DELETE"]),
    ] {
        for (index, event) in events.iter().enumerate() {
            conn.execute_batch(&format!(
                "DROP TRIGGER IF EXISTS model_tier_epoch_{table}_{index};
                 CREATE TRIGGER model_tier_epoch_{table}_{index} BEFORE {event} ON {table}
                 BEGIN
                   SELECT CASE WHEN NOT EXISTS(SELECT 1 FROM auth_meta WHERE key='{KEY}'
                     AND typeof(value)='integer' AND value>=0
                     AND value<=9223372036854775805-(value%2))
                     OR NOT EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1
                     AND typeof(incarnation)='text' AND length(incarnation)=32 AND length(CAST(incarnation AS BLOB))=32
                     AND incarnation NOT GLOB '*[^0-9a-f]*')
                     THEN RAISE(ABORT,'model_tier_authority_recovery_required') END;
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
                assert_eq!(next.incarnation, epoch.incarnation);
                assert!(next.counter > epoch.counter, stringify!($operation));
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
            assert!(read(&tx).unwrap().counter > before.counter);
            assert_eq!(read(&db.conn()).unwrap(), before);
            if commit { tx.commit().unwrap(); } else { tx.rollback().unwrap(); }
        }
        assert!(read(&db.conn()).unwrap().counter > before.counter);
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
            migrate(&conn).unwrap();
            assert!(read(&conn).is_err(), "migration must preserve damaged authority");
        }
    }

    #[test]
    fn pending_publication_survives_reopen_and_retry_refuses() {
        let (_db, home) = crate::test_support::test_db();
        let fence = {
            let conn = Connection::open(home.path()).unwrap();
            let tx = conn.unchecked_transaction().unwrap();
            let fence = begin_config(&tx).unwrap();
            tx.commit().unwrap();
            fence
        };
        let conn = Connection::open(home.path()).unwrap();
        assert!(read(&conn).is_err());
        let pending = value(&conn).unwrap();
        let tx = conn.unchecked_transaction().unwrap();
        assert!(begin_config(&tx).is_err());
        tx.execute("INSERT INTO model_tier_caps VALUES('department','sales','basic','system','now')", []).unwrap();
        assert!(value(&tx).unwrap().counter > pending.counter);
        assert!(read(&tx).is_err());
        finish_config(&tx, fence).unwrap();
        tx.rollback().unwrap();
        assert!(read(&conn).is_err());
        let tx = conn.unchecked_transaction().unwrap();
        assert!(begin_config(&tx).is_err());
        tx.rollback().unwrap();
        assert_eq!(value(&conn).unwrap(), pending);
    }

    #[test]
    fn near_max_begin_refuses_without_state_change() {
        let (db, _home) = crate::test_support::test_db();
        let conn = db.conn();
        conn.execute("UPDATE auth_meta SET value=?1 WHERE key=?2", params![i64::MAX - 1, KEY]).unwrap();
        let before = read(&conn).unwrap();
        let tx = conn.unchecked_transaction().unwrap();
        assert!(begin_config(&tx).is_err());
        tx.commit().unwrap();
        assert_eq!(read(&conn).unwrap(), before);
    }

    #[test]
    fn last_publication_reserves_finish_space_from_triggers() {
        let (db, _home) = crate::test_support::test_db();
        let conn = db.conn();
        conn.execute("UPDATE auth_meta SET value=?1 WHERE key=?2", params![i64::MAX - 3, KEY]).unwrap();
        let tx = conn.unchecked_transaction().unwrap();
        let fence = begin_config(&tx).unwrap();
        tx.commit().unwrap();
        let tx = conn.unchecked_transaction().unwrap();
        assert!(tx.execute("INSERT INTO model_tier_caps VALUES('department','sales','basic','system','now')", []).is_err());
        assert!(bump(&tx).is_err());
        finish_config(&tx, fence).unwrap();
        tx.commit().unwrap();
        assert_eq!(read(&conn).unwrap().counter, (i64::MAX - 1) as u64);
    }

    #[test]
    fn trigger_at_max_refuses_write_without_wrapping() {
        let (db, _home) = crate::test_support::test_db();
        let conn = db.conn();
        conn.execute("UPDATE auth_meta SET value=?1 WHERE key=?2", params![i64::MAX, KEY]).unwrap();
        let before = value(&conn).unwrap();
        assert!(conn.execute("INSERT INTO model_tier_caps VALUES('department','sales','basic','system','now')", []).is_err());
        assert_eq!(value(&conn).unwrap(), before);
        assert_eq!(conn.query_row("SELECT count(*) FROM model_tier_caps", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    }

    #[test]
    fn incarnation_migration_preserves_counter_and_never_repairs_damage() {
        let (db, _home) = crate::test_support::test_db();
        let conn = db.conn();
        let before = read(&conn).unwrap();
        conn.execute_batch("DROP TABLE model_tier_authority;
            DELETE FROM auth_meta WHERE key='model_tier_authority_version';").unwrap();
        migrate(&conn).unwrap();
        let migrated = read(&conn).unwrap();
        assert_ne!(migrated.incarnation, before.incarnation);
        assert_eq!(migrated.counter, before.counter);
        migrate(&conn).unwrap();
        assert_eq!(read(&conn).unwrap(), migrated);
        conn.execute_batch("DELETE FROM model_tier_authority").unwrap();
        migrate(&conn).unwrap();
        assert!(read(&conn).is_err());
        conn.execute_batch("DROP TABLE model_tier_authority").unwrap();
        migrate(&conn).unwrap();
        assert!(read(&conn).is_err());
    }
}
