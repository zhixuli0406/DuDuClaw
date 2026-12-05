use super::*;
use crate::test_support::test_db;
use crate::UserRole;

#[test]
fn cleanup_fence_v186_upgrade_is_additive_durable_and_idempotent() {
    use duduclaw_core::employee_incarnation as identity;
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("users.db");
    let db = UserDb::new(&path).unwrap();
    let user = db.create_user("legacy-cleanup@test.invalid", "Legacy", "password123", UserRole::Employee).unwrap();
    let nonce = identity::ensure(&db.conn(), "old-bot").unwrap();
    // v1.86-shaped auth store, with its existing employee identities intact.
    db.conn().execute_batch("DROP TABLE member_template_openings;
        DROP TABLE member_self_created_agents; DROP TABLE member_self_create_attempts;").unwrap();
    assert!(!identity::cleanup_pending(home.path(), "old-bot").unwrap());
    identity::require_cleanup_complete(home.path(), "old-bot").unwrap();
    identity::mark_cleanup_pending(home.path(), "old-bot").unwrap();
    identity::mark_cleanup_pending(home.path(), "old-bot").unwrap();
    drop(db);
    for _ in 0..2 {
        let db = UserDb::new(&path).unwrap();
        assert_eq!(db.get_user(&user.id).unwrap().unwrap().email, user.email);
        assert!(identity::cleanup_pending(home.path(), "old-bot").unwrap());
        assert!(identity::begin_creation(&db.conn(), "old-bot").is_err());
        assert!(identity::created(home.path(), "old-bot").is_err());
        assert_eq!(identity::last_issued(&db.conn(), "old-bot").unwrap().as_deref(), Some(nonce.as_str()));
        assert_eq!(identity::read(&db.conn(), "old-bot").unwrap().as_deref(), Some(nonce.as_str()));
        identity::require_cleanup_complete(home.path(), "unrelated").unwrap();
    }
    identity::complete_cleanup(home.path(), "old-bot").unwrap();
    identity::complete_cleanup(home.path(), "old-bot").unwrap();
    let db = UserDb::new(&path).unwrap();
    identity::begin_creation(&db.conn(), "old-bot").unwrap();
    assert_ne!(identity::ensure(&db.conn(), "old-bot").unwrap(), nonce);
    // A malformed marker directory is an error, never absence/permission.
    std::fs::remove_dir(home.path().join(".employee-cleanup-pending")).unwrap();
    std::fs::write(home.path().join(".employee-cleanup-pending"), "not a directory").unwrap();
    assert!(identity::require_cleanup_complete(home.path(), "old-bot").is_err());
}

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
        record_self_created_in(&tx, &record(&tx, "AI", "alice"), "").unwrap();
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

fn record(conn: &Connection, agent: &str, owner: &str) -> SelfCreatedAgent {
    duduclaw_core::employee_incarnation::ensure(conn, agent).unwrap();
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
        record_self_created_in(&tx, &record(&tx, "AI甲", "alice"), "分身").unwrap();
        record_self_created_in(&tx, &record(&tx, "AI乙", "bob"), "").unwrap();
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
        record_self_created_in(&tx, &record(&tx, "AI", "alice"), "").unwrap();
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
        assert!(record_self_created_in(&tx, &record(&tx, "other", "alice"), "").is_err());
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
        || Ok(1), |conn| { publish_file(home.path(), "sc-first"); duduclaw_core::employee_incarnation::ensure(conn, "sc-first").unwrap(); Ok(()) }).unwrap();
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
            || Ok(1), |conn| { publish_file(home.path(), "sc-new"); duduclaw_core::employee_incarnation::ensure(conn, "sc-new").unwrap(); Ok(()) });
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
                    |conn| { publish_file(home, name); duduclaw_core::employee_incarnation::ensure(conn, name).unwrap(); Ok(()) })
            }));
        }
        workers.into_iter().map(|worker| worker.join().unwrap()).collect::<Vec<_>>()
    });
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert_eq!(results.iter().filter(|r| **r == Err("self_create_member_limit".into())).count(), 1);
    assert_eq!(db.self_created_for(&member).unwrap().len(), 1);
}

fn deletion_fixture() -> (tempfile::TempDir, UserDb, crate::acl::UserContext, TemplateOpening) {
    let (home, db, member, opening) = publish_fixture();
    let seat = duduclaw_core::agent_seats::SeatAdmission::acquire(home.path()).unwrap();
    db.publish_self_created_under(&member, "sc-delete", &opening, "", &Default::default(), &seat, 0,
        || Ok(1), |conn| { publish_file(home.path(), "sc-delete"); duduclaw_core::employee_incarnation::ensure(conn, "sc-delete").unwrap(); Ok(()) }).unwrap();
    let mut ctx = db.live_user_context(&member).unwrap().unwrap();
    ctx.origin = crate::acl::ContextOrigin::DashboardSession;
    (home, db, ctx, opening)
}

#[test]
fn self_create_delete_authorization_is_current_and_owner_only() {
    let (home, db, ctx, _) = deletion_fixture();
    let other = db.create_user("other@test.invalid", "Other", "password123", UserRole::Employee).unwrap();
    let mut other_ctx = db.live_user_context(&other.id).unwrap().unwrap();
    other_ctx.origin = crate::acl::ContextOrigin::DashboardSession;
    let seat = duduclaw_core::agent_seats::SeatAdmission::acquire(home.path()).unwrap();
    let refused = |candidate: &crate::acl::UserContext, agent: &str| {
        assert!(db.delete_self_created_under(SelfCreateDeleteActor::Member(candidate), agent, &seat,
            || panic!("unauthorized publication"), || panic!("nothing to compensate")).is_err());
    };
    refused(&other_ctx, "sc-delete");
    refused(&ctx, "ordinary");
    let mut key = ctx.clone(); key.member_key_id = Some("key".into());
    refused(&key, "sc-delete");
    key = ctx.clone(); key.origin = crate::acl::ContextOrigin::MemberKey;
    refused(&key, "sc-delete");
    db.conn().execute("UPDATE users SET avatar_agent_id='sc-delete' WHERE id=?1", [&ctx.user_id]).unwrap();
    refused(&ctx, "sc-delete");
    db.conn().execute("UPDATE users SET avatar_agent_id=NULL WHERE id=?1", [&ctx.user_id]).unwrap();
    db.conn().execute("UPDATE users SET status='suspended' WHERE id=?1", [&ctx.user_id]).unwrap();
    refused(&ctx, "sc-delete");
    db.conn().execute("UPDATE users SET status='active', credential_epoch=credential_epoch+1 WHERE id=?1", [&ctx.user_id]).unwrap();
    refused(&ctx, "sc-delete");
    db.conn().execute("UPDATE users SET credential_epoch=credential_epoch-1 WHERE id=?1", [&ctx.user_id]).unwrap();
    db.conn().execute("DELETE FROM user_agent_bindings WHERE agent_name='sc-delete'", []).unwrap();
    refused(&ctx, "sc-delete");
    assert!(db.self_created_for(&ctx.user_id).unwrap()[0].deleted_at.is_none());
}

#[test]
fn self_create_delete_recounts_and_never_reuses_identity() {
    let (home, db, ctx, opening) = deletion_fixture();
    let seat = duduclaw_core::agent_seats::SeatAdmission::acquire(home.path()).unwrap();
    let path = home.path().join("agents/sc-delete/agent.toml");
    let before = std::fs::read_to_string(&path).unwrap();
    let generation = db.acl_generation().unwrap();
    db.delete_self_created_under(SelfCreateDeleteActor::Member(&ctx), "sc-delete", &seat,
        || std::fs::write(&path, before.replace("'active'", "'deleted'")).map_err(|e| e.to_string()),
        || panic!("successful delete must not compensate")).unwrap();
    assert!(db.acl_generation().unwrap() > generation);
    assert!(db.self_created_for(&ctx.user_id).unwrap()[0].deleted_at.is_some());
    assert!(duduclaw_core::agent_seats::seat_holders(home.path()).unwrap().is_empty());
    assert!(db.self_create_name_used("sc-delete").unwrap());
    assert_eq!(db.publish_self_created_under(&ctx.user_id, "sc-delete", &opening, "", &Default::default(), &seat, 1,
        || Ok(1), |_| panic!("deleted names cannot be reused")), Err("self_create_name_taken".into()));
    db.publish_self_created_under(&ctx.user_id, "sc-next", &opening, "", &Default::default(), &seat, 1,
        || Ok(1), |conn| { publish_file(home.path(), "sc-next"); duduclaw_core::employee_incarnation::ensure(conn, "sc-next").unwrap(); Ok(()) }).unwrap();
    assert_eq!(db.query_audit_log(Some(&ctx.user_id), Some("self_create.agent_deleted"), 10).unwrap().len(), 1);
}

#[test]
fn self_create_delete_admin_can_clean_departed_owner_and_audits_actor() {
    let (home, db, ctx, _) = deletion_fixture();
    let admin = db.create_user("admin@test.invalid", "Admin", "password123", UserRole::Admin).unwrap();
    let mut admin_ctx = db.live_user_context(&admin.id).unwrap().unwrap();
    admin_ctx.origin = crate::acl::ContextOrigin::DashboardSession;
    db.set_user_status(&ctx.user_id, crate::UserStatus::Offboarded).unwrap();
    db.conn().execute("DELETE FROM user_agent_bindings WHERE agent_name='sc-delete'", []).unwrap();
    assert_eq!(duduclaw_core::agent_seats::seat_holders(home.path()).unwrap().len(), 1);
    let seat = duduclaw_core::agent_seats::SeatAdmission::acquire(home.path()).unwrap();
    let path = home.path().join("agents/sc-delete/agent.toml");
    let before = std::fs::read_to_string(&path).unwrap();
    db.delete_self_created_under(SelfCreateDeleteActor::Admin(&admin_ctx), "sc-delete", &seat,
        || std::fs::write(&path, before.replace("'active'", "'deleted'")).map_err(|e| e.to_string()),
        || panic!("successful delete must not compensate")).unwrap();
    let entries = db.query_audit_log(Some(&admin.id), Some("self_create.agent_deleted"), 10).unwrap();
    assert_eq!(entries.len(), 1);
    let detail: serde_json::Value = serde_json::from_str(entries[0].detail.as_deref().unwrap()).unwrap();
    assert_eq!(detail["owner_user_id"], ctx.user_id);
    assert_eq!(detail["agent_name"], "sc-delete");
}

#[test]
fn self_create_delete_failure_compensates_file_and_rolls_back_audit() {
    for failure in ["audit", "publish", "recount", "commit"] {
        let (home, db, ctx, _) = deletion_fixture();
        if failure == "audit" {
            db.conn().execute_batch("CREATE TRIGGER reject_delete BEFORE INSERT ON auth_audit_log
                WHEN NEW.action='self_create.agent_deleted' BEGIN SELECT RAISE(ABORT, 'audit failed'); END;").unwrap();
        }
        if failure == "commit" {
            db.conn().execute_batch("CREATE TABLE deletion_parent(id INTEGER PRIMARY KEY);
                CREATE TABLE deletion_child(id INTEGER REFERENCES deletion_parent(id) DEFERRABLE INITIALLY DEFERRED);
                CREATE TRIGGER fail_delete_commit AFTER INSERT ON auth_audit_log
                WHEN NEW.action='self_create.agent_deleted' BEGIN INSERT INTO deletion_child VALUES(1); END;").unwrap();
        }
        let seat = duduclaw_core::agent_seats::SeatAdmission::acquire(home.path()).unwrap();
        let path = home.path().join("agents/sc-delete/agent.toml");
        let before = std::fs::read_to_string(&path).unwrap();
        let generation = db.acl_generation().unwrap();
        let compensated = std::cell::Cell::new(false);
        assert!(db.delete_self_created_under(SelfCreateDeleteActor::Member(&ctx), "sc-delete", &seat, || {
            assert_ne!(failure, "audit", "audit must precede publication");
            if failure != "recount" {
                std::fs::write(&path, before.replace("'active'", "'deleted'")).unwrap();
            }
            if failure == "publish" { Err("injected write error".into()) } else { Ok(()) }
        }, || {
            compensated.set(true);
            std::fs::write(&path, &before).map_err(|e| e.to_string())
        }).is_err(), "{failure}");
        assert_eq!(compensated.get(), failure != "audit", "{failure}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        assert!(db.self_created_for(&ctx.user_id).unwrap()[0].deleted_at.is_none());
        assert_eq!(db.acl_generation().unwrap(), generation);
        assert!(db.query_audit_log(None, Some("self_create.agent_deleted"), 10).unwrap().is_empty());
    }
}

#[test]
fn self_create_delete_retry_revalidates_authority_and_commits_once() {
    use crate::self_create::SelfCreateDeleteActor;
    for revoked in ["none", "personal", "binding", "owner", "epoch"] {
        let (home, db, ctx, _) = deletion_fixture();
        let path = home.path().join("agents/sc-delete/agent.toml");
        let before = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, before.replace("'active'", "'deleted'")).unwrap();
        match revoked {
            "personal" => {
                let mut conn = db.conn();
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
                assert!(crate::db::remove_personal_agent_in_transaction(&tx, "sc-delete", &ctx.user_id).unwrap());
                tx.commit().unwrap();
            }
            "binding" => { db.conn().execute("DELETE FROM user_agent_bindings WHERE agent_name='sc-delete'", []).unwrap(); }
            "owner" => { db.conn().execute("UPDATE member_self_created_agents SET owner_user_id='someone-else' WHERE agent_name='sc-delete'", []).unwrap(); }
            "epoch" => { db.conn().execute("UPDATE users SET credential_epoch=credential_epoch+1 WHERE id=?1", [&ctx.user_id]).unwrap(); }
            _ => {}
        }
        let seat = duduclaw_core::agent_seats::SeatAdmission::acquire(home.path()).unwrap();
        let published = std::cell::Cell::new(false);
        let result = db.delete_self_created_under(SelfCreateDeleteActor::Member(&ctx), "sc-delete", &seat,
            || { published.set(true); Ok(()) }, || panic!("no file mutation needs compensation"));
        if revoked == "none" {
            result.unwrap();
            assert!(published.get());
            assert!(db.self_created_for(&ctx.user_id).unwrap()[0].deleted_at.is_some());
            assert_eq!(db.query_audit_log(None, Some("self_create.agent_deleted"), 10).unwrap().len(), 1);
            assert!(db.authorize_self_created_delete(SelfCreateDeleteActor::Member(&ctx), "sc-delete").unwrap());
            db.delete_self_created_under(SelfCreateDeleteActor::Member(&ctx), "sc-delete", &seat,
                || Ok(()), || panic!("successful retry must not compensate")).unwrap();
            assert_eq!(db.query_audit_log(None, Some("self_create.agent_deleted"), 10).unwrap().len(), 1);
        } else {
            assert!(result.is_err(), "{revoked}");
            assert!(!published.get());
            assert!(db.query_audit_log(None, Some("self_create.agent_deleted"), 10).unwrap().is_empty());
        }
    }
}

#[test]
fn self_create_delete_committed_retry_revalidates_owner_and_identity() {
    for revoked in ["none", "personal", "binding", "owner", "epoch", "status", "password", "avatar"] {
        let (home, db, ctx, _) = deletion_fixture();
        let seat = duduclaw_core::agent_seats::SeatAdmission::acquire(home.path()).unwrap();
        let path = home.path().join("agents/sc-delete/agent.toml");
        let before = std::fs::read_to_string(&path).unwrap();
        db.delete_self_created_under(SelfCreateDeleteActor::Member(&ctx), "sc-delete", &seat,
            || std::fs::write(&path, before.replace("'active'", "'deleted'")).map_err(|e| e.to_string()),
            || panic!("initial deletion must commit")).unwrap();
        match revoked {
            "personal" => {
                let mut conn = db.conn();
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
                assert!(crate::db::remove_personal_agent_in_transaction(&tx, "sc-delete", &ctx.user_id).unwrap());
                tx.commit().unwrap();
            }
            "binding" => { db.conn().execute("DELETE FROM user_agent_bindings WHERE agent_name='sc-delete'", []).unwrap(); }
            "owner" => { db.conn().execute("UPDATE member_self_created_agents SET owner_user_id='someone-else' WHERE agent_name='sc-delete'", []).unwrap(); }
            "epoch" => { db.conn().execute("UPDATE users SET credential_epoch=credential_epoch+1 WHERE id=?1", [&ctx.user_id]).unwrap(); }
            "status" => { db.conn().execute("UPDATE users SET status='suspended' WHERE id=?1", [&ctx.user_id]).unwrap(); }
            "password" => { db.conn().execute("UPDATE users SET must_change_password=1 WHERE id=?1", [&ctx.user_id]).unwrap(); }
            "avatar" => { db.conn().execute("UPDATE users SET avatar_agent_id='sc-delete' WHERE id=?1", [&ctx.user_id]).unwrap(); }
            _ => {}
        }
        let result = db.authorize_self_created_delete(SelfCreateDeleteActor::Member(&ctx), "sc-delete");
        if revoked == "none" { assert_eq!(result, Ok(true)); }
        else { assert!(result.is_err(), "{revoked}"); }
        let published = std::cell::Cell::new(false);
        let result = db.delete_self_created_under(SelfCreateDeleteActor::Member(&ctx), "sc-delete", &seat,
            || { published.set(true); Ok(()) }, || panic!("retry must not compensate"));
        assert_eq!(result.is_ok(), revoked == "none", "{revoked}");
        assert_eq!(published.get(), revoked == "none", "{revoked}");
        assert_eq!(db.query_audit_log(None, Some("self_create.agent_deleted"), 10).unwrap().len(), 1);
    }
}

#[test]
fn self_create_delete_committed_retry_revalidates_admin() {
    let (home, db, ctx, _) = deletion_fixture();
    let admin = db.create_user("retry-admin@test.invalid", "Admin", "password123", UserRole::Admin).unwrap();
    let mut admin_ctx = db.live_user_context(&admin.id).unwrap().unwrap();
    admin_ctx.origin = crate::acl::ContextOrigin::DashboardSession;
    let seat = duduclaw_core::agent_seats::SeatAdmission::acquire(home.path()).unwrap();
    let path = home.path().join("agents/sc-delete/agent.toml");
    let before = std::fs::read_to_string(&path).unwrap();
    db.delete_self_created_under(SelfCreateDeleteActor::Admin(&admin_ctx), "sc-delete", &seat,
        || std::fs::write(&path, before.replace("'active'", "'deleted'")).map_err(|e| e.to_string()),
        || panic!("initial deletion must commit")).unwrap();
    // Status and role updates acquire their own seat admission after deletion.
    drop(seat);
    db.set_user_status(&ctx.user_id, crate::UserStatus::Offboarded).unwrap();
    db.conn().execute("DELETE FROM user_agent_bindings WHERE agent_name='sc-delete'", []).unwrap();
    assert_eq!(db.authorize_self_created_delete(SelfCreateDeleteActor::Admin(&admin_ctx), "sc-delete"), Ok(true));
    db.update_user(&admin.id, None, Some(UserRole::Employee), None).unwrap();
    assert!(db.authorize_self_created_delete(SelfCreateDeleteActor::Admin(&admin_ctx), "sc-delete").is_err());
    db.update_user(&admin.id, None, Some(UserRole::Admin), None).unwrap();
    db.conn().execute("UPDATE users SET credential_epoch=credential_epoch+1 WHERE id=?1", [&admin.id]).unwrap();
    assert!(db.authorize_self_created_delete(SelfCreateDeleteActor::Admin(&admin_ctx), "sc-delete").is_err());
}

#[test]
fn self_create_delete_incarnation_gate_refuses_replacement_or_missing_identity() {
    use crate::self_create::SelfCreateDeleteActor;
    for scenario in ["replacement_retired", "replacement_failed", "missing_binding", "missing_head"] {
        let (home, db, ctx, _) = deletion_fixture();
        let seat = duduclaw_core::agent_seats::SeatAdmission::acquire(home.path()).unwrap();
        let profile = home.path().join("agents/sc-delete/agent.toml");
        db.delete_self_created_under(SelfCreateDeleteActor::Member(&ctx), "sc-delete", &seat,
            || { std::fs::write(&profile, "[agent]\nname='sc-delete'\nrole='specialist'\nstatus='deleted'\n").unwrap(); Ok(()) },
            || panic!("successful deletion must not compensate")).unwrap();
        assert_eq!(db.authorize_self_created_delete(SelfCreateDeleteActor::Member(&ctx), "sc-delete"), Ok(true));
        match scenario {
            "replacement_retired" => {
                duduclaw_core::employee_incarnation::created(home.path(), "sc-delete").unwrap();
                // Retirement of a newer employee must not revive old deletion authority.
                duduclaw_core::employee_incarnation::deleted(home.path(), "sc-delete").unwrap();
            }
            "replacement_failed" => {
                let conn = db.conn();
                duduclaw_core::employee_incarnation::begin_creation(&conn, "sc-delete").unwrap();
                conn.execute_batch("CREATE TRIGGER refuse_replacement BEFORE INSERT ON google_employee_incarnations
                    BEGIN SELECT RAISE(ABORT, 'injected issuance failure'); END;").unwrap();
                assert!(duduclaw_core::employee_incarnation::ensure(&conn, "sc-delete").is_err());
                // Re-running migration cannot refill a deliberately invalidated head.
                duduclaw_core::employee_incarnation::migrate(&conn).unwrap();
            }
            "missing_binding" => {
                db.conn().execute("UPDATE member_self_created_agents SET employee_nonce=NULL", []).unwrap();
            }
            "missing_head" => {
                db.conn().execute("DELETE FROM employee_incarnation_heads WHERE agent_id='sc-delete'", []).unwrap();
            }
            _ => unreachable!(),
        }
        assert_eq!(db.authorize_self_created_delete(SelfCreateDeleteActor::Member(&ctx), "sc-delete"),
            Err("self_create_ineligible".into()), "{scenario}");
        assert!(db.delete_self_created_under(SelfCreateDeleteActor::Member(&ctx), "sc-delete", &seat,
            || panic!("replacement must not be published"), || panic!("replacement must not be compensated")).is_err());
    }
}

#[test]
fn self_create_incarnation_migration_only_backfills_proven_matches_once() {
    use crate::self_create::SelfCreateDeleteActor;
    let (_home, db, ctx, _) = deletion_fixture();
    let conn = db.conn();
    let nonce = duduclaw_core::employee_incarnation::read(&conn, "sc-delete").unwrap().unwrap();
    conn.execute_batch("ALTER TABLE member_self_created_agents DROP COLUMN employee_nonce;").unwrap();
    migrate(&conn).unwrap();
    let bound: Option<String> = conn.query_row("SELECT employee_nonce FROM member_self_created_agents", [], |r| r.get(0)).unwrap();
    assert_eq!(bound.as_deref(), Some(nonce.as_str()));
    conn.execute_batch("ALTER TABLE member_self_created_agents DROP COLUMN employee_nonce;").unwrap();
    // A pre-binding audit has no immutable identity: name/owner alone is not proof.
    conn.execute("UPDATE auth_audit_log SET detail='{}' WHERE action='self_create.agent_created'", []).unwrap();
    migrate(&conn).unwrap();
    let bound: Option<String> = conn.query_row("SELECT employee_nonce FROM member_self_created_agents", [], |r| r.get(0)).unwrap();
    assert_eq!(bound, None);
    conn.execute("UPDATE auth_audit_log SET detail=?1 WHERE action='self_create.agent_created'",
        [serde_json::json!({"employee_nonce": nonce}).to_string()]).unwrap();
    migrate(&conn).unwrap();
    drop(conn);
    assert_eq!(db.authorize_self_created_delete(SelfCreateDeleteActor::Member(&ctx), "sc-delete"),
        Err("self_create_ineligible".into()));
}


#[test]
fn self_create_incarnation_migration_refuses_replacement_and_deleted_legacy_rows() {
    for deleted in [false, true] {
        let (_home, db, _, _) = deletion_fixture();
        let conn = db.conn();
        conn.execute_batch("ALTER TABLE member_self_created_agents DROP COLUMN employee_nonce;").unwrap();
        if deleted {
            conn.execute("UPDATE member_self_created_agents SET deleted_at='committed'", []).unwrap();
            duduclaw_core::employee_incarnation::retire(&conn, "sc-delete").unwrap();
        } else {
            duduclaw_core::employee_incarnation::begin_creation(&conn, "sc-delete").unwrap();
            duduclaw_core::employee_incarnation::ensure(&conn, "sc-delete").unwrap();
        }
        migrate(&conn).unwrap();
        let bound: Option<String> = conn.query_row("SELECT employee_nonce FROM member_self_created_agents", [], |r| r.get(0)).unwrap();
        assert_eq!(bound, None);
    }
}
