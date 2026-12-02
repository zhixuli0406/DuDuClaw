use super::*;
use crate::test_support::test_db;
use crate::UserRole;

#[test]
fn self_create_legacy_upgrade_preserves_all_user_columns() {
    let (db, path) = test_db();
    let user = db.create_user("legacy@example.com", "舊成員", "password123", UserRole::Employee).unwrap();
    let before: Vec<rusqlite::types::Value> = {
        let conn = db.conn();
        let mut stmt = conn.prepare("SELECT * FROM users WHERE id=?1").unwrap();
        let columns = stmt.column_count();
        stmt.query_row([&user.id], |row| (0..columns).map(|i| row.get(i)).collect()).unwrap()
    };
    // v1.86 shape: all legacy tables/columns, none of the three new tables.
    db.conn().execute_batch("DROP TABLE member_template_openings;
        DROP TABLE member_self_created_agents; DROP TABLE member_self_create_attempts;").unwrap();
    drop(db);
    let db = UserDb::new(path.path()).unwrap();
    {
        let conn = db.conn();
        migrate(&conn).unwrap();
        migrate(&conn).unwrap();
        let mut stmt = conn.prepare("SELECT * FROM users WHERE id=?1").unwrap();
        let columns = stmt.column_count();
        let after: Vec<rusqlite::types::Value> = stmt.query_row([&user.id],
            |row| (0..columns).map(|i| row.get(i)).collect()).unwrap();
        assert_eq!(before, after);
        for table in ["member_template_openings", "member_self_created_agents", "member_self_create_attempts"] {
            let count: i64 = conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0)).unwrap();
            assert_eq!(count, 0);
        }
    }
    db.open_template(&user.id, "範本", 1, &[]).unwrap();
    migrate(&db.conn()).unwrap();
    assert_eq!(db.openings().unwrap().len(), 1);
    // Downgrade is additive: legacy code ignores these tables; no data is removed.
}

#[test]
fn self_create_migration_idempotent_preserves_records() {
    let (db, _path) = test_db();
    db.open_template("admin", "範本", 2, &["can_schedule_tasks".into()]).unwrap();
    db.record_attempt("alice", 100000).unwrap();
    {
        let mut conn = db.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
        record_self_created_in(&tx, &record("AI", "alice"), "").unwrap();
        tx.commit().unwrap();
    }
    let openings = db.openings().unwrap();
    let agents = db.self_created_for("alice").unwrap();
    let generation = db.acl_generation().unwrap();
    migrate(&db.conn()).unwrap();
    migrate(&db.conn()).unwrap();
    assert_eq!(db.openings().unwrap(), openings);
    assert_eq!(db.self_created_for("alice").unwrap(), agents);
    assert_eq!(db.acl_generation().unwrap(), generation);
    let count: i64 = db.conn().query_row("SELECT COUNT(*) FROM member_self_create_attempts", [], |r| r.get(0)).unwrap();
    assert_eq!(count, 1);
}

#[test]
fn self_create_openings_revision_and_invalid_permissions() {
    let (db, _path) = test_db();
    let generation = db.acl_generation().unwrap();
    db.open_template("admin", "範本", 1, &["can_schedule_tasks".into()]).unwrap();
    assert!(db.acl_generation().unwrap() > generation);
    db.open_template("admin", "範本", 2, &[]).unwrap();
    assert_eq!(db.openings().unwrap()[0].revision, 2);
    assert!(db.open_template("admin", "bad", 0, &[]).is_err());
    assert!(db.open_template("admin", "bad", 1, &["can_create_agents".into()]).is_err());
    for raw in [r#"["can_schedule_tasks","future_permission"]"#, "{}", "null", "[1]", "broken"] {
        db.conn().execute("UPDATE member_template_openings SET kept_permissions=?1", [raw]).unwrap();
        assert!(db.openings().unwrap().is_empty(), "{raw}");
    }
    db.open_template("admin", "範本", 3, &[]).unwrap();
    assert!(db.close_template("admin", "範本").unwrap());
    let generation = db.acl_generation().unwrap();
    assert!(!db.close_template("admin", "範本").unwrap());
    assert_eq!(db.acl_generation().unwrap(), generation);
    assert!(db.openings().unwrap().is_empty());
    assert_eq!(db.query_audit_log(None, Some("self_create.template_opened"), 10).unwrap().len(), 3);
    assert_eq!(db.query_audit_log(None, Some("self_create.template_closed"), 10).unwrap().len(), 1);
}

#[test]
fn self_create_attempt_count_and_cleanup() {
    let (db, _path) = test_db();
    let now = 100000;
    let generation = db.acl_generation().unwrap();
    for (user, at) in [("other", now - 86401), ("other", now - 86400),
        ("member", now - 3601), ("member", now - 3600)] {
        db.conn().execute("INSERT INTO member_self_create_attempts VALUES(?1, ?2)", params![user, at]).unwrap();
    }
    assert_eq!(db.record_attempt("member", now).unwrap(), 2);
    assert_eq!(db.record_attempt("member", now).unwrap(), 3);
    assert_eq!(db.record_attempt("other", now).unwrap(), 1);
    assert_eq!(db.acl_generation().unwrap(), generation, "attempts do not invalidate ACL caches");
    let remaining: i64 = db.conn().query_row("SELECT COUNT(*) FROM member_self_create_attempts
        WHERE user_id='other' AND attempted_at < ?1", [now], |r| r.get(0)).unwrap();
    assert_eq!(remaining, 1, "exact 24-hour boundary retained, older row removed globally");
    assert!(db.record_attempt("member", -1).is_err());
    assert!(db.query_audit_log(None, Some("self_create.attempt_recorded"), 10).unwrap().is_empty());
}

fn record(agent: &str, owner: &str) -> SelfCreatedAgent {
    SelfCreatedAgent { agent_name: agent.into(), owner_user_id: owner.into(), template_key: "範本".into(),
        template_revision: 2, created_at: Utc::now().to_rfc3339(), deleted_at: None }
}

#[test]
fn self_create_records_and_owner_scoped_deletion() {
    let (db, _path) = test_db();
    let generation = db.acl_generation().unwrap();
    {
        let mut conn = db.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
        record_self_created_in(&tx, &record("AI甲", "alice"), "分身").unwrap();
        record_self_created_in(&tx, &record("AI乙", "bob"), "").unwrap();
        tx.commit().unwrap();
    }
    assert!(db.acl_generation().unwrap() > generation);
    assert_eq!(db.self_created_for("alice").unwrap().len(), 1);
    let generation = db.acl_generation().unwrap();
    assert!(!db.mark_deleted("bob", "AI甲").unwrap());
    assert_eq!(db.acl_generation().unwrap(), generation);
    assert!(db.mark_deleted("alice", "AI甲").unwrap());
    let deleted_at = db.self_created_for("alice").unwrap()[0].deleted_at.clone();
    assert!(deleted_at.is_some());
    assert!(!db.mark_deleted("alice", "AI甲").unwrap());
    assert_eq!(db.self_created_for("alice").unwrap()[0].deleted_at, deleted_at);
    assert!(db.self_created_for("bob").unwrap()[0].deleted_at.is_none());
    assert_eq!(db.query_audit_log(None, Some("self_create.agent_created"), 10).unwrap().len(), 2);
    assert_eq!(db.query_audit_log(None, Some("self_create.agent_deleted"), 10).unwrap().len(), 1);
}

#[test]
fn self_create_audit_failure_rolls_back_all_writes() {
    let (db, _path) = test_db();
    db.open_template("admin", "範本", 1, &[]).unwrap();
    {
        let mut conn = db.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
        record_self_created_in(&tx, &record("AI", "alice"), "").unwrap();
        tx.commit().unwrap();
        conn.execute_batch("CREATE TRIGGER reject_self_create_audit BEFORE INSERT ON auth_audit_log
            WHEN NEW.action LIKE 'self_create.%' BEGIN SELECT RAISE(ABORT, 'audit unavailable'); END;").unwrap();
    }
    let generation = db.acl_generation().unwrap();
    assert!(db.open_template("admin", "範本", 2, &[]).is_err());
    assert_eq!(db.openings().unwrap()[0].revision, 1);
    assert!(db.close_template("admin", "範本").is_err());
    assert_eq!(db.openings().unwrap().len(), 1);
    assert_eq!(db.record_attempt("alice", 100000).unwrap(), 1,
        "attempt recording is independent of auth audit availability");
    let count: i64 = db.conn().query_row("SELECT COUNT(*) FROM member_self_create_attempts", [], |r| r.get(0)).unwrap();
    assert_eq!(count, 1);
    assert!(db.mark_deleted("alice", "AI").is_err());
    assert!(db.self_created_for("alice").unwrap()[0].deleted_at.is_none());
    {
        let mut conn = db.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
        assert!(record_self_created_in(&tx, &record("other", "alice"), "").is_err());
        tx.rollback().unwrap();
    }
    assert_eq!(db.self_created_for("alice").unwrap().len(), 1);
    assert_eq!(db.acl_generation().unwrap(), generation);
}

#[test]
fn self_create_missing_tables_fail_closed() {
    let (db, _path) = test_db();
    db.conn().execute_batch("DROP TABLE member_template_openings;
        DROP TABLE member_self_created_agents; DROP TABLE member_self_create_attempts;").unwrap();
    assert!(db.openings().is_err());
    assert!(db.self_created_for("alice").is_err());
    assert!(db.record_attempt("alice", 100000).is_err());
    assert!(db.mark_deleted("alice", "AI").is_err());
}

#[test]
fn self_create_admin_open_consent_and_current_role_are_transactional() {
    let (db, _path) = test_db();
    let admin = db.create_user("opening-admin@example.com", "Admin", "password123", UserRole::Admin).unwrap();
    db.open_template_acknowledged(&admin.id, "company-test", 1, &["can_schedule_tasks".into()], &["capabilities.system_operator".into()]).unwrap();
    let entries = db.query_audit_log(Some(&admin.id), Some("self_create.template_opened"), 10).unwrap();
    let detail: serde_json::Value = serde_json::from_str(entries[0].detail.as_deref().unwrap()).unwrap();
    assert_eq!(detail["forced_off"], serde_json::json!(["capabilities.system_operator"]));
    assert_eq!(detail["acknowledged_by"], admin.id);
    assert!(detail["acknowledged_at"].is_string());
    db.update_user(&admin.id, None, Some(UserRole::Employee), None).unwrap();
    assert!(db.open_template_acknowledged(&admin.id, "company-test", 2, &[], &[]).is_err());
    assert!(db.close_template_as_admin(&admin.id, "company-test").is_err());
    assert_eq!(db.openings().unwrap()[0].revision, 1);
    db.update_user(&admin.id, None, Some(UserRole::Admin), None).unwrap();
    assert!(db.close_template_as_admin(&admin.id, "company-test").unwrap());
    assert!(db.openings().unwrap().is_empty());
}

#[test]
fn self_create_admin_open_audit_failure_rolls_back() {
    let (db, _path) = test_db();
    let admin = db.create_user("audit-admin@example.com", "Admin", "password123", UserRole::Admin).unwrap();
    db.conn().execute_batch("CREATE TRIGGER fail_open_audit BEFORE INSERT ON auth_audit_log
        BEGIN SELECT RAISE(FAIL, 'audit unavailable'); END;").unwrap();
    assert!(db.open_template_acknowledged(&admin.id, "company-test", 1, &[], &[]).is_err());
    assert!(db.openings().unwrap().is_empty());
}

fn publish_fixture() -> (tempfile::TempDir, UserDb, String, TemplateOpening) {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir(home.path().join("agents")).unwrap();
    let db = UserDb::new(&home.path().join("users.db")).unwrap();
    let user = db.create_user("member@test.invalid", "Member", "password123", UserRole::Employee).unwrap();
    db.open_template("admin", "template", 1, &[]).unwrap();
    let opening = db.openings().unwrap().remove(0);
    (home, db, user.id, opening)
}

fn publish_file(home: &std::path::Path, agent: &str) {
    let dir = home.join("agents").join(agent);
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("agent.toml"), format!("[agent]\nname='{agent}'\nrole='specialist'\nstatus='active'\n")).unwrap();
}

#[test]
fn self_create_publish_identity_atomic_and_not_team_granted() {
    let (home, db, member, opening) = publish_fixture();
    let manager = db.create_user("manager@test.invalid", "Manager", "password123", UserRole::Manager).unwrap();
    db.set_manager(&member, Some(&manager.id)).unwrap();
    let seat = duduclaw_core::agent_seats::SeatAdmission::acquire(home.path()).unwrap();
    db.publish_self_created_under(&member, "sc-first", &opening, "", &Default::default(), &seat, 1,
        || Ok(1), |_| { publish_file(home.path(), "sc-first"); Ok(()) }).unwrap();
    assert_eq!(crate::db::personal_agent_owner(&db.conn(), "sc-first").unwrap(), Some(member.clone()));
    assert_eq!(db.get_user_agents(&member).unwrap()[0].access_level, crate::AccessLevel::Owner);
    assert!(crate::org::team_grants_on(&db.conn(), &manager.id).unwrap().is_empty());
    assert_eq!(db.avatar_agent(&member).unwrap(), None);
    assert_eq!(db.self_created_for(&member).unwrap().len(), 1);
    assert_eq!(duduclaw_core::agent_seats::seat_holders(home.path()).unwrap().len(), 1);
    let live = ["sc-first".to_string()].into_iter().collect();
    assert_eq!(db.publish_self_created_under(&member, "sc-second", &opening, "", &live, &seat, 0,
        || Ok(1), |_| panic!("quota refusal must precede publication")), Err("self_create_member_limit".into()));
}

#[test]
fn self_create_publish_rechecks_settings_opening_avatar_and_stale_names() {
    let (home, db, member, opening) = publish_fixture();
    db.bind_agent(&member, "sc-old", crate::AccessLevel::Owner).unwrap();
    let seat = duduclaw_core::agent_seats::SeatAdmission::acquire(home.path()).unwrap();
    let no_publish = |_: &Connection| -> Result<(), String> { panic!("must not publish") };
    assert_eq!(db.publish_self_created_under(&member, "sc-new", &opening, "", &Default::default(), &seat, 0,
        || Err("self_create_disabled".into()), no_publish), Err("self_create_disabled".into()));
    assert_eq!(db.publish_self_created_under(&member, "sc-new", &opening, "old-avatar", &Default::default(), &seat, 0,
        || Ok(1), no_publish), Err("self_create_retry".into()));
    db.open_template("admin", "template", 2, &[]).unwrap();
    assert_eq!(db.publish_self_created_under(&member, "sc-new", &opening, "", &Default::default(), &seat, 0,
        || Ok(1), no_publish), Err("self_create_template_changed".into()));
    let opening = db.openings().unwrap().remove(0);
    assert_eq!(db.publish_self_created_under(&member, "sc-old", &opening, "", &Default::default(), &seat, 0,
        || Ok(1), no_publish), Err("self_create_name_taken".into()));
}

#[test]
fn self_create_publish_recount_and_audit_failure_roll_back_identity() {
    for audit_failure in [false, true] {
        let (home, db, member, opening) = publish_fixture();
        let seat = duduclaw_core::agent_seats::SeatAdmission::acquire(home.path()).unwrap();
        publish_file(home.path(), "ordinary");
        if audit_failure {
            db.conn().execute_batch("CREATE TRIGGER refuse_created BEFORE INSERT ON auth_audit_log
                WHEN NEW.action='self_create.agent_created' BEGIN SELECT RAISE(ABORT,'fixture'); END;").unwrap();
        }
        let result = db.publish_self_created_under(&member, "sc-new", &opening, "", &Default::default(), &seat, 1,
            || Ok(1), |_| { publish_file(home.path(), "sc-new"); Ok(()) });
        assert!(result.is_err());
        if !audit_failure { assert_eq!(result, Err("self_create_company_full".into())); }
        assert!(db.self_created_for(&member).unwrap().is_empty());
        assert!(db.get_user_agents(&member).unwrap().is_empty());
        assert_eq!(crate::db::personal_agent_owner(&db.conn(), "sc-new").unwrap(), None);
        // The gateway owns filesystem compensation; auth owns SQL rollback.
        std::fs::remove_dir_all(home.path().join("agents/sc-new")).unwrap();
    }
}

#[test]
fn self_create_publish_parallel_member_limit_one() {
    let (home, db, member, opening) = publish_fixture();
    let db = std::sync::Arc::new(db);
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let results = std::thread::scope(|scope| {
        let mut workers = vec![];
        for name in ["sc-a", "sc-b"] {
            let db = db.clone(); let barrier = barrier.clone();
            let home = home.path(); let member = &member; let opening = &opening;
            workers.push(scope.spawn(move || {
                barrier.wait();
                let seat = duduclaw_core::agent_seats::SeatAdmission::acquire(home).unwrap();
                let live = duduclaw_core::agent_seats::seat_holders(home).unwrap().into_iter().map(|s| s.id).collect();
                db.publish_self_created_under(member, name, opening, "", &live, &seat, 0, || Ok(1),
                    |_| { publish_file(home, name); Ok(()) })
            }));
        }
        workers.into_iter().map(|worker| worker.join().unwrap()).collect::<Vec<_>>()
    });
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert_eq!(results.iter().filter(|r| **r == Err("self_create_member_limit".into())).count(), 1);
    assert_eq!(db.self_created_for(&member).unwrap().len(), 1);
}
