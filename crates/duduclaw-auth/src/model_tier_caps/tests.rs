use super::*;
use crate::test_support::test_db;
use crate::AccessLevel;

fn member(db: &UserDb, name: &str, role: UserRole) -> String {
    db.create_user(&format!("{name}@test.invalid"), name, "test-password-123", role).unwrap().id
}
fn put(db: &UserDb, scope: CapScope, subject: &str, level: &str) {
    db.set_model_tier_cap(&UserContext::admin_fallback(), scope, subject, level, || Ok(())).unwrap();
}
fn rank(id: &str) -> Option<usize> { ["basic", "standard", "advanced"].iter().position(|x| *x == id) }

#[test]
fn migration_idempotent() {
    let (db, _home) = test_db();
    let id = member(&db, "member", UserRole::Employee);
    put(&db, CapScope::User, &id, "basic");
    let generation = db.acl_generation().unwrap();
    let epoch = crate::model_tier_epoch::read(&db.conn()).unwrap();
    for _ in 0..2 { crate::db::migrate_model_tier_caps(&db.conn()).unwrap(); }
    assert_eq!(db.list_model_tier_caps().unwrap()[0].level_id, "basic");
    assert_eq!(db.acl_generation().unwrap(), generation);
    assert_eq!(crate::model_tier_epoch::read(&db.conn()).unwrap(), epoch);
    let conn = db.conn();
    let triggers: i64 = conn.query_row("SELECT COUNT(*) FROM sqlite_schema WHERE name='model_tier_caps_user_delete'",
        [], |row| row.get(0)).unwrap();
    assert_eq!(triggers, 1);
    assert!(conn.execute("INSERT INTO model_tier_caps VALUES('other','subject','basic','system','now')", []).is_err());
}

#[test]
fn user_delete_removes_cap() {
    let (db, _home) = test_db();
    let id = member(&db, "member", UserRole::Employee);
    put(&db, CapScope::User, &id, "basic");
    put(&db, CapScope::Department, "sales", "standard");
    let generation = db.acl_generation().unwrap();
    db.conn().execute("DELETE FROM users WHERE id=?1", [&id]).unwrap();
    let rows = db.list_model_tier_caps().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].scope, CapScope::Department);
    assert!(db.acl_generation().unwrap() > generation);
}

#[test]
fn set_writes_audit_and_bumps_generation() {
    let (db, _home) = test_db();
    let id = member(&db, "member", UserRole::Employee);
    let generation = db.acl_generation().unwrap();
    put(&db, CapScope::User, &id, "standard");
    assert_eq!(db.acl_generation().unwrap(), generation + 1);
    let entries = db.query_audit_log(Some("system"), Some("model_tier_cap_set"), 10).unwrap();
    assert_eq!(entries.len(), 1);
    let detail: serde_json::Value = serde_json::from_str(entries[0].detail.as_deref().unwrap()).unwrap();
    assert_eq!(detail, serde_json::json!({"scope":"user", "subject":id, "old":null, "new":"standard"}));
    put(&db, CapScope::User, &id, "basic");
    assert_eq!(db.acl_generation().unwrap(), generation + 2);
    db.clear_model_tier_cap(&UserContext::admin_fallback(), CapScope::User, &id).unwrap();
    assert_eq!(db.acl_generation().unwrap(), generation + 3);
    assert!(db.list_model_tier_caps().unwrap().is_empty());
    let entries = db.query_audit_log(Some("system"), Some("model_tier_cap_cleared"), 10).unwrap();
    let detail: serde_json::Value = serde_json::from_str(entries[0].detail.as_deref().unwrap()).unwrap();
    assert_eq!(detail["old"], "basic");
    assert!(detail["new"].is_null());
}

#[test]
fn effective_cap_takes_stricter() {
    let (db, _home) = test_db();
    let id = member(&db, "member", UserRole::Employee);
    db.set_department(&id, Some("sales")).unwrap();
    assert_eq!(db.member_model_caps(&id).unwrap().effective_cap(rank).unwrap(), None);
    put(&db, CapScope::User, &id, "standard");
    assert_eq!(db.member_model_caps(&id).unwrap().effective_cap(rank).unwrap().as_deref(), Some("standard"));
    put(&db, CapScope::Department, "sales", "basic");
    assert_eq!(db.member_model_caps(&id).unwrap().effective_cap(rank).unwrap().as_deref(), Some("basic"));
    put(&db, CapScope::Department, "sales", "advanced");
    assert_eq!(db.member_model_caps(&id).unwrap().effective_cap(rank).unwrap().as_deref(), Some("standard"));
    db.clear_model_tier_cap(&UserContext::admin_fallback(), CapScope::User, &id).unwrap();
    assert_eq!(db.member_model_caps(&id).unwrap().effective_cap(rank).unwrap().as_deref(), Some("advanced"));
}

#[test]
fn admin_exempt_but_unknown_levels_and_missing_users_fail_closed() {
    let (db, _home) = test_db();
    let admin = member(&db, "admin", UserRole::Admin);
    db.set_department(&admin, Some("sales")).unwrap();
    put(&db, CapScope::User, &admin, "missing");
    put(&db, CapScope::Department, "sales", "basic");
    assert_eq!(db.member_model_caps(&admin).unwrap().effective_cap(rank).unwrap(), None);
    assert_eq!(db.member_model_caps("missing"), Err(CapError::Permission));
    let id = member(&db, "member", UserRole::Employee);
    db.set_department(&id, Some("sales")).unwrap();
    put(&db, CapScope::User, &id, "missing");
    assert_eq!(db.member_model_caps(&id).unwrap().effective_cap(rank), Err(CapError::UnknownLevel));
    db.conn().execute("UPDATE users SET status='suspended' WHERE id=?1", [&id]).unwrap();
    assert_eq!(db.member_model_caps(&id), Err(CapError::Permission));
}

#[test]
fn audit_or_validation_failure_rolls_back_cap_and_generation() {
    let (db, _home) = test_db();
    let id = member(&db, "member", UserRole::Employee);
    put(&db, CapScope::User, &id, "basic");
    let generation = db.acl_generation().unwrap();
    assert_eq!(db.set_model_tier_cap(&UserContext::admin_fallback(), CapScope::User, &id, "advanced",
        || Err(CapError::UnknownLevel)), Err(CapError::UnknownLevel));
    db.conn().execute_batch("CREATE TRIGGER refuse_cap_audit BEFORE INSERT ON auth_audit_log
        WHEN NEW.action IN ('model_tier_cap_set','model_tier_cap_cleared')
        BEGIN SELECT RAISE(ABORT,'audit unavailable'); END;").unwrap();
    assert!(db.set_model_tier_cap(&UserContext::admin_fallback(), CapScope::User, &id, "advanced", || Ok(())).is_err());
    assert!(db.clear_model_tier_cap(&UserContext::admin_fallback(), CapScope::User, &id).is_err());
    assert_eq!(db.list_model_tier_caps().unwrap()[0].level_id, "basic");
    assert_eq!(db.acl_generation().unwrap(), generation);
}

#[test]
fn live_actor_must_be_admin_and_not_a_member_key() {
    let (db, _home) = test_db();
    let id = member(&db, "member", UserRole::Employee);
    let cached = UserContext { user_id: id.clone(), role: UserRole::Admin, ..UserContext::admin_fallback() };
    let key = UserContext { member_key_id: Some("key".into()), ..UserContext::admin_fallback() };
    let key_origin = UserContext { origin: ContextOrigin::MemberKey, ..UserContext::admin_fallback() };
    for ctx in [cached, key, key_origin] {
        assert_eq!(db.set_model_tier_cap(&ctx, CapScope::User, &id, "basic", || Ok(())), Err(CapError::Permission));
        assert_eq!(db.clear_model_tier_cap(&ctx, CapScope::User, &id), Err(CapError::Permission));
    }
    assert!(db.list_model_tier_caps().unwrap().is_empty());
}

#[test]
fn missing_table_read_only_database_fails_closed() {
    let (db, home) = test_db();
    let id = member(&db, "member", UserRole::Employee);
    db.conn().execute_batch("DROP TABLE model_tier_caps").unwrap();
    let reader = UserDb::open_read_only(home.path()).unwrap();
    assert!(reader.list_model_tier_caps().is_err());
    assert_eq!(reader.member_model_caps(&id), Err(CapError::Unreadable));
}

#[test]
fn affected_count_uses_distinct_active_non_admin_owners() {
    let (db, _home) = test_db();
    for (name, role) in [("first", UserRole::Employee), ("second", UserRole::Manager),
        ("admin", UserRole::Admin), ("gone", UserRole::Employee)] {
        let id = member(&db, name, role);
        db.set_department(&id, Some("sales")).unwrap();
        let agent = if name == "second" { "first" } else { name };
        db.bind_agent(&id, agent, AccessLevel::Owner).unwrap();
        db.bind_agent(&id, "viewer-only", AccessLevel::Viewer).unwrap();
        if name == "gone" { db.conn().execute("UPDATE users SET status='suspended' WHERE id=?1", [&id]).unwrap(); }
    }
    put(&db, CapScope::Department, "sales", "basic");
    assert_eq!(db.list_model_tier_caps().unwrap()[0].affected_agent_count, 1);
}
