use super::*;
use crate::{UserRole, test_support::test_db};

struct BoundSealer;
impl OdooSecretSealer for BoundSealer {
    fn seal(&self, plaintext: &[u8], aad: &[u8]) -> Result<Vec<u8>, String> {
        let mut out = aad.to_vec();
        out.push(0);
        out.extend_from_slice(plaintext);
        Ok(out)
    }
    fn open(&self, ct: &[u8], aad: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
        let mut prefix = aad.to_vec();
        prefix.push(0);
        ct.strip_prefix(prefix.as_slice()).map(|s| Zeroizing::new(s.to_vec()))
            .ok_or_else(|| "binding mismatch".into())
    }
}
fn put(db: &UserDb, id: &str) {
    db.odoo_credential_put(id, "member@example.test", 7, "Member", "hidden-api-key", "server-a", &BoundSealer).unwrap();
}
#[test]
fn odoo_credential_lifecycle_and_metadata() {
    let (db, _home) = test_db();
    let user = db.create_user("member@test.invalid", "Member", "password", UserRole::Employee).unwrap();
    assert!(db.odoo_credential_status(&user.id).unwrap().is_none());
    put(&db, &user.id);
    let status = db.odoo_credential_status(&user.id).unwrap().unwrap();
    assert_eq!(status.rev, 1);
    assert!(!serde_json::to_string(&status).unwrap().contains("hidden-api-key"));
    assert!(!serde_json::to_string(&status).unwrap().contains("secret"));
    let secret = db.odoo_credential_unseal(&user.id, "server-a", &BoundSealer).unwrap().unwrap();
    assert_eq!(&*secret.secret, "hidden-api-key");
    assert!(!format!("{secret:?}").contains("hidden-api-key"));
    put(&db, &user.id);
    db.odoo_credential_mark_state(&user.id, 1, "invalid").unwrap();
    assert_eq!(db.odoo_credential_status(&user.id).unwrap().unwrap().rev, 2);
    assert_eq!(db.odoo_credential_status(&user.id).unwrap().unwrap().state, "ok");
    db.odoo_credential_touch(&user.id).unwrap();
    assert!(db.odoo_credential_status(&user.id).unwrap().unwrap().last_used_at.is_some());
    assert!(db.odoo_credential_delete(&user.id).unwrap());
    assert!(!db.odoo_credential_delete(&user.id).unwrap());
}
#[test]
fn odoo_credential_aad_prevents_cross_member_copy() {
    let (db, _home) = test_db();
    let a = db.create_user("a@test.invalid", "A", "password", UserRole::Employee).unwrap();
    let b = db.create_user("b@test.invalid", "B", "password", UserRole::Employee).unwrap();
    put(&db, &a.id);
    put(&db, &b.id);
    db.conn().execute("UPDATE member_odoo_credentials SET secret_ct=(SELECT secret_ct FROM member_odoo_credentials WHERE user_id=?1) WHERE user_id=?2", params![a.id, b.id]).unwrap();
    assert!(db.odoo_credential_unseal(&b.id, "server-a", &BoundSealer).is_err());
}
#[test]
fn odoo_credential_offboarding_and_inactive_users() {
    let (db, _home) = test_db();
    let user = db.create_user("a@test.invalid", "A", "password", UserRole::Employee).unwrap();
    put(&db, &user.id);
    db.conn().execute("UPDATE users SET status='suspended' WHERE id=?1", [&user.id]).unwrap();
    assert!(db.odoo_credential_unseal(&user.id, "server-a", &BoundSealer).unwrap().is_none());
    assert!(db.odoo_credential_put(&user.id, "a", 7, "A", "key", "server-a", &BoundSealer).is_err());
    db.conn().execute("UPDATE users SET status='offboarded' WHERE id=?1", [&user.id]).unwrap();
    assert!(db.odoo_credential_status(&user.id).unwrap().is_none());
}
#[test]
fn odoo_credential_server_and_state_gates() {
    let (db, _home) = test_db();
    let user = db.create_user("a@test.invalid", "A", "password", UserRole::Employee).unwrap();
    put(&db, &user.id);
    assert!(db.odoo_credential_unseal(&user.id, "server-b", &BoundSealer).unwrap().is_none());
    assert_eq!(db.odoo_credential_status(&user.id).unwrap().unwrap().state, "needs_reverify");
    for state in ["invalid", "needs_reverify"] {
        db.odoo_credential_mark_state(&user.id, 1, state).unwrap();
        assert!(db.odoo_credential_unseal(&user.id, "server-a", &BoundSealer).unwrap().is_none());
    }
    assert!(db.odoo_credential_mark_state(&user.id, 1, "ok").is_err());
    assert!(db.odoo_credential_unseal_for_reverification(&user.id, 1, &BoundSealer).unwrap().is_some());
    assert!(!db.odoo_credential_reverified(&user.id, 2, 7, "A", "server-b").unwrap());
    assert!(db.odoo_credential_reverified(&user.id, 1, 7, "A", "server-b").unwrap());
    assert!(db.odoo_credential_unseal(&user.id, "server-b", &BoundSealer).unwrap().is_some());
    db.odoo_credential_delete(&user.id).unwrap();
    assert!(!db.odoo_credential_reverified(&user.id, 2, 7, "A", "server-b").unwrap());
}
#[test]
fn odoo_credential_admin_list_is_masked_and_live() {
    let (db, _home) = test_db();
    let member = db.create_user("m@test.invalid", "Member", "password", UserRole::Employee).unwrap();
    let admin = db.create_user("a@test.invalid", "Admin", "password", UserRole::Admin).unwrap();
    put(&db, &member.id);
    assert!(db.odoo_credentials_admin_list(&member.id).is_err());
    assert!(db.odoo_credential_admin_revoke(&member.id, &admin.id).is_err());
    let rows = db.odoo_credentials_admin_list(&admin.id).unwrap();
    assert_eq!(rows.len(), 1);
    let rendered = serde_json::to_string(&rows).unwrap();
    assert!(!rendered.contains("secret"));
    assert!(!rendered.contains("hidden-api-key"));
    db.conn().execute("UPDATE users SET role='employee' WHERE id=?1", [&admin.id]).unwrap();
    assert!(db.odoo_credentials_admin_list(&admin.id).is_err());
}
#[test]
fn odoo_credential_init_is_idempotent_and_status_does_not_select_ciphertext() {
    let (db, home) = test_db();
    let user = db.create_user("a@test.invalid", "A", "password", UserRole::Employee).unwrap();
    put(&db, &user.id);
    drop(db);
    let db = UserDb::new(home.path()).unwrap();
    assert_eq!(db.odoo_credential_status(&user.id).unwrap().unwrap().rev, 1);
    // Removing the ciphertext column proves metadata queries do not select it.
    db.conn().execute_batch("ALTER TABLE member_odoo_credentials DROP COLUMN secret_ct;").unwrap();
    assert!(db.odoo_credential_status(&user.id).unwrap().is_some());
}


struct NeverOpen;
impl OdooSecretSealer for NeverOpen {
    fn seal(&self, _: &[u8], _: &[u8]) -> Result<Vec<u8>, String> { panic!("must not seal") }
    fn open(&self, _: &[u8], _: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> { panic!("must not unseal") }
}

#[test]
fn odoo_credential_epoch_revokes_use_and_reverification_until_reentered() {
    let (db, _home) = test_db();
    let user = db.create_user("epoch@test.invalid", "Member", "password", UserRole::Employee).unwrap();
    put(&db, &user.id);
    db.conn().execute("UPDATE users SET credential_epoch=credential_epoch+1 WHERE id=?1", [&user.id]).unwrap();
    // Metadata reflects revocation even before the first attempted unseal.
    assert_eq!(db.odoo_credential_status(&user.id).unwrap().unwrap().state, "needs_reverify");
    assert!(db.odoo_credential_unseal(&user.id, "server-a", &NeverOpen).unwrap().is_none());
    let stored: String = db.conn().query_row("SELECT state FROM member_odoo_credentials WHERE user_id=?1",
        [&user.id], |r| r.get(0)).unwrap();
    assert_eq!(stored, "needs_reverify");
    assert!(db.odoo_credential_unseal_for_reverification(&user.id, 1, &NeverOpen).unwrap().is_none());
    assert!(!db.odoo_credential_reverified(&user.id, 1, 7, "Member", "server-a").unwrap());
    put(&db, &user.id);
    let epoch: i64 = db.conn().query_row("SELECT credential_epoch FROM member_odoo_credentials WHERE user_id=?1",
        [&user.id], |r| r.get(0)).unwrap();
    assert_eq!(epoch, 1);
    assert_eq!(db.odoo_credential_status(&user.id).unwrap().unwrap().state, "ok");
    assert!(db.odoo_credential_unseal(&user.id, "server-a", &BoundSealer).unwrap().is_some());
}

#[test]
fn odoo_credential_reverification_detects_epoch_without_prior_unseal() {
    let (db, _home) = test_db();
    let user = db.create_user("test@test.invalid", "Member", "password", UserRole::Employee).unwrap();
    put(&db, &user.id);
    db.conn().execute("UPDATE users SET credential_epoch=credential_epoch+1 WHERE id=?1", [&user.id]).unwrap();
    // An already-running remote verification must not restore this credential.
    assert!(!db.odoo_credential_reverified(&user.id, 1, 7, "Member", "server-a").unwrap());
    assert!(db.odoo_credential_unseal_for_reverification(&user.id, 1, &NeverOpen).unwrap().is_none());
    let stored: String = db.conn().query_row("SELECT state FROM member_odoo_credentials WHERE user_id=?1",
        [&user.id], |r| r.get(0)).unwrap();
    assert_eq!(stored, "needs_reverify");
}

#[test]
fn odoo_credential_epoch_migration_is_idempotent_and_legacy_rows_fail_closed() {
    let (db, _home) = test_db();
    let user = db.create_user("legacy@test.invalid", "Member", "password", UserRole::Employee).unwrap();
    put(&db, &user.id);
    db.conn().execute_batch("ALTER TABLE member_odoo_credentials DROP COLUMN credential_epoch;").unwrap();
    migrate(&db.conn()).unwrap();
    migrate(&db.conn()).unwrap();
    let epoch: i64 = db.conn().query_row("SELECT credential_epoch FROM member_odoo_credentials WHERE user_id=?1",
        [&user.id], |r| r.get(0)).unwrap();
    assert_eq!(epoch, -1);
    assert!(db.odoo_credential_unseal(&user.id, "server-a", &NeverOpen).unwrap().is_none());
    assert!(db.odoo_credential_unseal_for_reverification(&user.id, 1, &NeverOpen).unwrap().is_none());
    assert!(!db.odoo_credential_reverified(&user.id, 1, 7, "Member", "server-a").unwrap());
    put(&db, &user.id);
    assert!(db.odoo_credential_unseal(&user.id, "server-a", &BoundSealer).unwrap().is_some());
}

#[test]
fn odoo_credential_suspended_and_deleted_accounts_never_unseal() {
    let (db, _home) = test_db();
    let user = db.create_user("inactive@test.invalid", "Member", "password", UserRole::Employee).unwrap();
    put(&db, &user.id);
    db.conn().execute("UPDATE users SET status='suspended' WHERE id=?1", [&user.id]).unwrap();
    assert!(db.odoo_credential_unseal(&user.id, "server-a", &NeverOpen).unwrap().is_none());
    assert!(db.odoo_credential_unseal_for_reverification(&user.id, 1, &NeverOpen).unwrap().is_none());
    assert!(!db.odoo_credential_reverified(&user.id, 1, 7, "Member", "server-a").unwrap());
    db.conn().execute("DELETE FROM users WHERE id=?1", [&user.id]).unwrap();
    assert!(db.odoo_credential_unseal(&user.id, "server-a", &NeverOpen).unwrap().is_none());
    assert!(db.odoo_credential_status(&user.id).unwrap().is_none());
}

#[test]
fn odoo_credential_count_active_avatars_is_read_only_and_reports_errors() {
    let (db, path) = test_db();
    assert_eq!(db.odoo_credential_count_active_avatars().unwrap(), 0);
    for (email, status, avatar, credential) in [
        ("counted@test.invalid", "active", Some("avatar-a"), true),
        ("no-credential@test.invalid", "active", Some("avatar-b"), false),
        ("no-avatar@test.invalid", "active", None, true),
        ("suspended@test.invalid", "suspended", Some("avatar-c"), true),
        ("offboarded@test.invalid", "offboarded", Some("avatar-d"), true),
    ] {
        let user = db.create_user(email, "Member", "password", UserRole::Employee).unwrap();
        if credential { put(&db, &user.id); }
        db.conn().execute("UPDATE users SET status=?2,avatar_agent_id=?3 WHERE id=?1",
            params![user.id, status, avatar]).unwrap();
    }
    // Counts include stored credentials regardless of verification state or epoch.
    for state in ["ok", "invalid", "needs_reverify"] {
        db.conn().execute("UPDATE member_odoo_credentials SET state=?1,credential_epoch=-1", [state]).unwrap();
        assert_eq!(db.odoo_credential_count_active_avatars().unwrap(), 1);
    }
    // No sealed secrets are needed, and a read-only handle can run the query.
    db.conn().execute_batch("ALTER TABLE member_odoo_credentials DROP COLUMN secret_ct;").unwrap();
    let read_only = UserDb::open_read_only(path.path()).unwrap();
    assert_eq!(read_only.odoo_credential_count_active_avatars().unwrap(), 1);
    let state: String = db.conn().query_row("SELECT state FROM member_odoo_credentials LIMIT 1", [], |r| r.get(0)).unwrap();
    assert_eq!(state, "needs_reverify");
    db.conn().execute_batch("DROP TABLE member_odoo_credentials;").unwrap();
    assert!(db.odoo_credential_count_active_avatars().is_err());
    assert!(read_only.odoo_credential_count_active_avatars().is_err());
}

#[test]
fn assignee_requires_a_unique_live_member_before_resolving_the_target() {
    let (db, _home) = test_db();
    let a = db.create_user("a@test.invalid", "Alex", "password", UserRole::Employee).unwrap();
    let b = db.create_user("b@test.invalid", "Alex", "password", UserRole::Employee).unwrap();
    db.conn().execute("UPDATE users SET primary_agent_id='sales', avatar_agent_id='avatar',
        must_change_password=0 WHERE id=?1", [&a.id]).unwrap();
    db.conn().execute("UPDATE users SET must_change_password=0 WHERE id=?1", [&b.id]).unwrap();
    for name in ["sales", "avatar"] {
        db.conn().execute("INSERT INTO user_agent_bindings(user_id, agent_name, access_level, bound_at)
            VALUES(?1, ?2, 'operator', 'now')", params![a.id, name]).unwrap();
    }
    put(&db, &a.id);
    let first = db.odoo_assignee("server-a", 7).unwrap().unwrap();
    assert_eq!(first.target, "sales");
    assert!(db.odoo_assignee("server-b", 7).unwrap().is_none());
    put(&db, &b.id);
    assert!(db.odoo_assignee("server-a", 7).unwrap().is_none());
    assert!(db.odoo_assignee_secret("server-a", 7, &first, &BoundSealer).is_err());
    db.odoo_credential_delete(&b.id).unwrap();
    db.conn().execute("DELETE FROM user_agent_bindings WHERE user_id=?1 AND agent_name='sales'", [&a.id]).unwrap();
    assert!(db.odoo_assignee("server-a", 7).unwrap().is_none());
    db.conn().execute("UPDATE users SET primary_agent_id=NULL WHERE id=?1", [&a.id]).unwrap();
    let fallback = db.odoo_assignee("server-a", 7).unwrap().unwrap();
    assert!(fallback.fallback && fallback.target == "avatar");
    assert!(db.odoo_assignee_secret("server-a", 7, &fallback, &BoundSealer).is_ok());
    put(&db, &a.id);
    assert!(db.odoo_assignee_secret("server-a", 7, &fallback, &BoundSealer).is_err());
}
