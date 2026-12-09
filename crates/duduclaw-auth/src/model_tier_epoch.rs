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

// A wholly missing pair or an entirely erased auth_meta may be recreated.
// Otherwise a surviving component is evidence of corruption. Even after a full
// metadata erase, a corrupt surviving incarnation must still refuse recovery.
fn invalid_writer_state_sql() -> String {
    format!("EXISTS(SELECT 1 FROM auth_meta WHERE key='{KEY}' AND
        (typeof(value)!='integer' OR value<0 OR value>9223372036854775805-(value%2)))
        OR EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1 AND
        (typeof(incarnation)!='text' OR length(incarnation)!=32 OR length(CAST(incarnation AS BLOB))!=32
         OR incarnation GLOB '*[^0-9a-f]*'))
        OR ((EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1)
            != EXISTS(SELECT 1 FROM auth_meta WHERE key='{KEY}'))
            AND EXISTS(SELECT 1 FROM auth_meta))")
}

// Used inside both BEFORE triggers and explicit department writer transactions.
// SQLite's randomblob supplies a fresh ID at execution time, never at migration.
// The transaction's write lock keeps the pair atomic. Guards avoid conflicting
// inserts even under an outer statement's conflict policy (including UPSERT).
fn writer_recovery_sql() -> String {
    format!("INSERT INTO auth_audit_log(user_id,action,target,detail,ip,timestamp)
        SELECT NULL,'model_tiers.authority.reinitialized','model_tier_authority',
            'model tier authority re-initialized by writer',NULL,strftime('%Y-%m-%dT%H:%M:%fZ','now')
        WHERE NOT EXISTS(SELECT 1 FROM auth_meta)
            OR (NOT EXISTS(SELECT 1 FROM auth_meta WHERE key='{KEY}')
                AND NOT EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1));
        UPDATE model_tier_authority SET incarnation=lower(hex(randomblob(16)))
        WHERE singleton=1 AND NOT EXISTS(SELECT 1 FROM auth_meta);
        INSERT INTO model_tier_authority(singleton,incarnation)
        SELECT 1,lower(hex(randomblob(16)))
        WHERE NOT EXISTS(SELECT 1 FROM auth_meta WHERE key='{KEY}')
            AND NOT EXISTS(SELECT 1 FROM model_tier_authority WHERE singleton=1)
        ON CONFLICT(singleton) DO NOTHING;
        INSERT INTO auth_meta(key,value) SELECT '{KEY}',0
        WHERE NOT EXISTS(SELECT 1 FROM auth_meta WHERE key='{KEY}')
        ON CONFLICT(key) DO NOTHING;")
}

/// Reserve an extra step when publication is pending, so finish cannot overflow.
pub fn bump(conn: &Connection) -> Result<(), String> {
    if conn.is_autocommit() { return Err("model tier epoch requires a transaction".into()); }
    let invalid: bool = conn.query_row(&format!("SELECT {}", invalid_writer_state_sql()), [], |row| row.get(0))
        .map_err(|_| RECOVERY_CODE)?;
    if invalid { return Err(RECOVERY_CODE.into()); }
    // Keep recovery, audit and bump atomic even if the caller catches an error.
    conn.execute_batch("SAVEPOINT model_tier_writer").map_err(|_| RECOVERY_CODE)?;
    let result = (|| {
        conn.execute_batch(&writer_recovery_sql()).map_err(|_| RECOVERY_CODE)?;
        advance(conn, 2).map(|_| ())
    })();
    if result.is_err() {
        conn.execute_batch("ROLLBACK TO model_tier_writer").map_err(|_| RECOVERY_CODE)?;
    }
    conn.execute_batch("RELEASE model_tier_writer").map_err(|_| RECOVERY_CODE)?;
    result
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
                   SELECT CASE WHEN {invalid}
                     THEN RAISE(ABORT,'model_tier_authority_recovery_required') END;
                   {recovery}
                   UPDATE auth_meta SET value=value+2 WHERE key='{KEY}';
                 END;",
                invalid = invalid_writer_state_sql(), recovery = writer_recovery_sql()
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
    fn missing_rows_recover_atomically_for_every_writer() {
        for missing in ["DELETE FROM auth_meta WHERE key='model_tier_authority_epoch'; DELETE FROM model_tier_authority",
            "DELETE FROM auth_meta; DELETE FROM model_tier_authority"] {
            for writer in ["INSERT INTO model_tier_caps VALUES('department','sales','basic','system','now')",
                "UPDATE users SET department='sales' WHERE id='writer'",
                "INSERT INTO user_agent_bindings(user_id,agent_name,access_level,bound_at) VALUES('writer','agent','owner','now')",
                "explicit bump"] {
                let (db, _home) = crate::test_support::test_db();
                let conn = db.conn();
                conn.execute("INSERT INTO users(id,email,display_name,password_hash,role,status,created_at,updated_at)
                    VALUES('writer','writer@test.invalid','Writer','unused','employee','active','now','now')", []).unwrap();
                let before = read(&conn).unwrap();
                conn.execute_batch(missing).unwrap();
                assert_eq!(read(&conn), Err(RECOVERY_CODE.into()));
                migrate(&conn).unwrap();
                assert!(read(&conn).is_err(), "migration must not recover missing rows");
                for commit in [false, true] {
                    let tx = conn.unchecked_transaction().unwrap();
                    if writer == "explicit bump" { bump(&tx).unwrap(); }
                    else { tx.execute(writer, []).unwrap(); }
                    let after = read(&tx).unwrap();
                    assert_ne!(after.incarnation, before.incarnation);
                    assert_eq!(after.counter, 2);
                    let audits: i64 = tx.query_row("SELECT count(*) FROM auth_audit_log
                        WHERE detail='model tier authority re-initialized by writer'", [], |r| r.get(0)).unwrap();
                    assert_eq!(audits, 1);
                    if commit { tx.commit().unwrap(); }
                    else {
                        tx.rollback().unwrap();
                        assert_eq!(read(&conn), Err(RECOVERY_CODE.into()));
                        let audits: i64 = conn.query_row("SELECT count(*) FROM auth_audit_log
                            WHERE detail='model tier authority re-initialized by writer'", [], |r| r.get(0)).unwrap();
                        assert_eq!(audits, 0);
                    }
                }
                assert_ne!(read(&conn).unwrap().incarnation, before.incarnation);
            }
        }
    }

    #[test]
    fn bind_agent_reinitializes_after_all_auth_meta_rows_are_deleted() {
        let (db, _home) = crate::test_support::test_db();
        let user = db.create_user("writer@test.invalid", "Writer", "test-password-123", UserRole::Employee).unwrap();
        let before = read(&db.conn()).unwrap();
        {
            let conn = db.conn();
            conn.execute_batch("DELETE FROM auth_meta;
                CREATE TRIGGER refuse_binding_after_recovery AFTER INSERT ON user_agent_bindings
                BEGIN SELECT RAISE(ABORT,'binding refused'); END;").unwrap();
        }
        assert_eq!(read(&db.conn()), Err(RECOVERY_CODE.into()));
        assert!(db.acl_generation().is_err());
        assert!(db.bind_agent(&user.id, "agent", AccessLevel::Viewer).is_err());
        {
            let conn = db.conn();
            let incarnation: String = conn.query_row("SELECT incarnation FROM model_tier_authority
                WHERE singleton=1", [], |r| r.get(0)).unwrap();
            assert_eq!(incarnation, before.incarnation);
            let rows: i64 = conn.query_row("SELECT count(*) FROM auth_meta", [], |r| r.get(0)).unwrap();
            assert_eq!(rows, 0);
            let audits: i64 = conn.query_row("SELECT count(*) FROM auth_audit_log
                WHERE action='model_tiers.authority.reinitialized'", [], |r| r.get(0)).unwrap();
            assert_eq!(audits, 0);
            conn.execute_batch("DROP TRIGGER refuse_binding_after_recovery").unwrap();
        }
        db.bind_agent(&user.id, "agent", AccessLevel::Viewer).unwrap();
        let recovered = read(&db.conn()).unwrap();
        assert_ne!(recovered.incarnation, before.incarnation);
        assert_eq!(recovered.counter, 2);
        assert_eq!(db.acl_generation().unwrap(), 2);
        db.bind_agent(&user.id, "agent", AccessLevel::Owner).unwrap();
        let after = read(&db.conn()).unwrap();
        assert_eq!(after.incarnation, recovered.incarnation);
        assert!(after.counter > recovered.counter);
        let audits: i64 = db.conn().query_row("SELECT count(*) FROM auth_audit_log
            WHERE action='model_tiers.authority.reinitialized'", [], |r| r.get(0)).unwrap();
        assert_eq!(audits, 1);
    }

    #[test]
    fn repeated_trigger_rows_and_upserts_recover_only_once() {
        for missing in [false, true] {
            let (db, _home) = crate::test_support::test_db();
            let conn = db.conn();
            let before = read(&conn).unwrap();
            if missing {
                conn.execute_batch("DELETE FROM auth_meta WHERE key='model_tier_authority_epoch';
                    DELETE FROM model_tier_authority").unwrap();
            }
            let tx = conn.unchecked_transaction().unwrap();
            // An outer UPSERT used to override the trigger's INSERT OR IGNORE,
            // producing a duplicate auth_meta key on an otherwise valid write.
            let insert = "INSERT INTO model_tier_caps VALUES
                ('department','sales','basic','system','now'),
                ('department','support','basic','system','now')
                ON CONFLICT(scope,subject) DO UPDATE SET level_id=excluded.level_id";
            tx.execute(insert, []).unwrap();
            let recovered = read(&tx).unwrap();
            assert_eq!(recovered.incarnation == before.incarnation, !missing);
            tx.execute(insert, []).unwrap();
            tx.execute("UPDATE model_tier_caps SET level_id='basic'", []).unwrap();
            bump(&tx).unwrap();
            bump(&tx).unwrap();
            let after = read(&tx).unwrap();
            assert_eq!(after.incarnation, recovered.incarnation);
            assert!(after.counter > recovered.counter);
            let audits: i64 = tx.query_row("SELECT count(*) FROM auth_audit_log
                WHERE action='model_tiers.authority.reinitialized'", [], |r| r.get(0)).unwrap();
            assert_eq!(audits, i64::from(missing));
            tx.commit().unwrap();
            assert_eq!(read(&conn).unwrap(), after);
        }
    }

    #[test]
    fn competing_writer_preserves_the_recovered_authority() {
        let (db, home) = crate::test_support::test_db();
        let conn = db.conn();
        let other = Connection::open(home.path()).unwrap();
        other.busy_timeout(std::time::Duration::ZERO).unwrap();
        conn.execute_batch("DELETE FROM auth_meta WHERE key='model_tier_authority_epoch';
            DELETE FROM model_tier_authority").unwrap();
        let tx = conn.unchecked_transaction().unwrap();
        bump(&tx).unwrap();
        let recovered = read(&tx).unwrap();
        let insert = "INSERT INTO model_tier_caps VALUES('department','sales','basic','system','now')";
        let err = other.execute(insert, []).unwrap_err();
        assert_eq!(err.sqlite_error_code(), Some(rusqlite::ErrorCode::DatabaseBusy));
        tx.commit().unwrap();
        other.execute(insert, []).unwrap();
        let after = read(&other).unwrap();
        assert_eq!(after.incarnation, recovered.incarnation);
        assert_eq!(after.counter, recovered.counter + 2);
        let audits: i64 = other.query_row("SELECT count(*) FROM auth_audit_log
            WHERE action='model_tiers.authority.reinitialized'", [], |r| r.get(0)).unwrap();
        assert_eq!(audits, 1);
    }

    #[test]
    fn missing_component_never_repairs_surviving_damage() {
        for damage in [
            "DELETE FROM auth_meta WHERE key='model_tier_authority_epoch'",
            "DELETE FROM model_tier_authority",
            "DELETE FROM auth_meta WHERE key IN ('model_tier_authority_epoch','model_tier_authority_version')",
            "DELETE FROM auth_meta; UPDATE model_tier_authority SET incarnation='bad'",
            "UPDATE model_tier_authority SET incarnation='bad'",
            "DELETE FROM auth_meta WHERE key='model_tier_authority_epoch'; UPDATE model_tier_authority SET incarnation='bad'",
            "DELETE FROM model_tier_authority; UPDATE auth_meta SET value=-1 WHERE key='model_tier_authority_epoch'",
            "DELETE FROM model_tier_authority; UPDATE auth_meta SET value='invalid' WHERE key='model_tier_authority_epoch'",
            "DELETE FROM model_tier_authority; UPDATE auth_meta SET value=1.5 WHERE key='model_tier_authority_epoch'",
            "DELETE FROM model_tier_authority; UPDATE auth_meta SET value=1 WHERE key='model_tier_authority_epoch'",
            "DELETE FROM model_tier_authority; UPDATE auth_meta SET value=9223372036854775806 WHERE key='model_tier_authority_epoch'",
        ] {
            let (db, _home) = crate::test_support::test_db();
            let conn = db.conn();
            conn.execute_batch(damage).unwrap();
            migrate(&conn).unwrap();
            let tx = conn.unchecked_transaction().unwrap();
            assert!(tx.execute("INSERT INTO model_tier_caps VALUES('department','sales','basic','system','now')", []).is_err());
            assert_eq!(bump(&tx), Err(RECOVERY_CODE.into()));
            tx.commit().unwrap();
            assert!(read(&conn).is_err());
            let audits: i64 = conn.query_row("SELECT count(*) FROM auth_audit_log
                WHERE detail='model tier authority re-initialized by writer'", [], |r| r.get(0)).unwrap();
            assert_eq!(audits, 0);
        }
    }

    #[test]
    fn corrupt_or_exhausted_epoch_refuses_writers() {
        for value in ["-1", "'invalid'", "1.5", "9223372036854775807"] {
            let (db, _home) = crate::test_support::test_db();
            let conn = db.conn();
            conn.execute_batch(&format!("UPDATE auth_meta SET value={value} WHERE key='{KEY}'")).unwrap();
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
        for damaged in ["bad", "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA", "éaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"] {
            conn.execute("UPDATE model_tier_authority SET incarnation=?1", [damaged]).unwrap();
            migrate(&conn).unwrap();
            assert!(read(&conn).is_err());
            let stored: String = conn.query_row("SELECT incarnation FROM model_tier_authority WHERE singleton=1", [], |r| r.get(0)).unwrap();
            assert_eq!(stored, damaged, "migration must preserve corrupt incarnation");
        }
        conn.execute("UPDATE model_tier_authority SET incarnation=?1", [&migrated.incarnation]).unwrap();
        for damaged in ["-1", "'invalid'", "1.5"] {
            conn.execute_batch(&format!("UPDATE auth_meta SET value={damaged} WHERE key='{KEY}'")).unwrap();
            migrate(&conn).unwrap();
            assert!(read(&conn).is_err(), "migration must preserve corrupt counter");
            assert!(conn.execute("INSERT INTO model_tier_caps VALUES('department','sales','basic','system','now')", []).is_err());
        }
        conn.execute_batch("DELETE FROM model_tier_authority").unwrap();
        migrate(&conn).unwrap();
        assert!(read(&conn).is_err());
        conn.execute_batch("DROP TABLE model_tier_authority").unwrap();
        migrate(&conn).unwrap();
        assert!(read(&conn).is_err());
    }
}
