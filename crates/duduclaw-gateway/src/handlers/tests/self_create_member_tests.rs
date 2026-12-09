use super::*;
use crate::{company_templates as company, member_self_create::policy};
use duduclaw_auth::{acl::ContextOrigin, UserStatus};
use super::super::self_create_member_rpc::{METHODS, protected_mode_response};
use std::collections::BTreeMap;

struct Fixture {
    home: crate::fs_safe::GatewayTestHome, h: MethodHandler, db: Arc<UserDb>, ctx: UserContext,
    template: company::CompanyTemplate,
}

async fn fixture() -> Fixture {
    let home = crate::fs_safe::gateway_private_test_home();
    std::fs::write(home.path().join("config.toml"), "[member_self_create]\nenabled=true\n").unwrap();
    std::fs::create_dir(home.path().join("agents")).unwrap();
    let db = Arc::new(UserDb::new(&home.path().join("users.db")).unwrap());
    let user = db.create_user("member@test.invalid", "Member", "password123", UserRole::Employee).unwrap();
    let mut ctx = db.live_user_context(&user.id).unwrap().unwrap();
    ctx.origin = ContextOrigin::DashboardSession;
    let mut table: toml::Table = include_str!("../../../../../templates/evaluator/agent.toml").parse().unwrap();
    table.entry("capabilities").or_insert_with(|| toml::Value::Table(toml::Table::new()))
        .as_table_mut().unwrap().insert("allowed_tools".into(), toml::Value::Array(vec!["Read".into()]));
    let template = company::create(home.path(), "自建範本", "範本摘要", &toml::to_string(&table).unwrap(),
        "# Private role text", "", BTreeMap::from([("note".into(), "# Private skill text".into())]), false, vec![]).unwrap();
    db.open_template("admin", &template.id, template.revision as i64, &[]).unwrap();
    let h = MethodHandler::new(home.path().into()).await;
    h.set_user_db(db.clone(), Arc::new(JwtConfig::new(b"self-create-member-secret-12345678"))).await;
    h.set_test_edition(Some(duduclaw_core::EditionProfile::Enterprise)).await;
    h.set_agent_cap_fixture(Some(0)).await;
    Fixture { home, h, db, ctx, template }
}

fn request(f: &Fixture) -> Value {
    json!({"template_id": format!("company:{}", f.template.id),
        "revision": f.template.revision, "display_name": "  我的助理🦀  "})
}
fn payload(frame: WsFrame) -> Value {
    match frame {
        WsFrame::Response { ok: true, payload: Some(value), .. } => value,
        other => panic!("expected success: {other:?}"),
    }
}
fn error(frame: WsFrame) -> Value {
    match frame {
        WsFrame::Response { ok: false, error: Some(value), .. } => value,
        other => panic!("expected refusal: {other:?}"),
    }
}
fn count(f: &Fixture, table: &str) -> i64 {
    let conn = rusqlite::Connection::open(f.home.path().join("users.db")).unwrap();
    let sql = match table {
        "attempts" => "SELECT COUNT(*) FROM member_self_create_attempts",
        "refused" => "SELECT COUNT(*) FROM auth_audit_log WHERE action='self_create.refused'",
        "created" => "SELECT COUNT(*) FROM auth_audit_log WHERE action='self_create.agent_created'",
        _ => panic!("unknown test count"),
    };
    conn.query_row(sql, [], |row| row.get(0)).unwrap()
}

#[tokio::test]
async fn self_create_over_cap_rejected() {
    let f = fixture().await;
    std::fs::write(f.home.path().join("config.toml"), "[member_self_create]\nenabled=true\n[model_tiers]\nlevels=[{id='basic',label='基本'},{id='advanced',label='進階'}]\nassign={}\n").unwrap();
    f.db.set_model_tier_cap(&UserContext::admin_fallback(),
        duduclaw_auth::model_tier_caps::CapScope::User, &f.ctx.user_id, "basic", || Ok(())).unwrap();
    let response = error(f.h.handle("me.self_create.create", request(&f), &f.ctx).await);
    assert_eq!(response["code"], "model_tier_exceeded", "{response}");
    assert!(f.db.self_created_for(&f.ctx.user_id).unwrap().is_empty());
    assert_eq!(count(&f, "created"), 0);
    assert_eq!(count(&f, "refused"), 1);
    assert!(std::fs::read_dir(f.home.path().join("agents")).unwrap().all(|entry|
        !entry.unwrap().path().join("agent.toml").exists()));
}

#[tokio::test]
async fn self_create_member_browser_only_and_explicit_authorization() {
    let f = fixture().await;
    for method in METHODS {
        assert!(super::super::member_contract::member_key_method(method).is_none());
        assert_eq!(super::super::dashboard_scope::minimum_role(method), Some(UserRole::Employee));
        assert!(super::super::gates::is_enterprise_only_method(method));
        for origin in [ContextOrigin::MemberKey, ContextOrigin::AdminToken, ContextOrigin::Other] {
            let mut ctx = f.ctx.clone(); ctx.origin = origin;
            assert_eq!(error(f.h.handle_self_create_member(method, request(&f), &ctx).await)["code"],
                "self_create_browser_only");
        }
        let mut ctx = f.ctx.clone(); ctx.member_key_id = Some("forged-provenance".into());
        assert_eq!(error(f.h.handle_self_create_member(method, request(&f), &ctx).await)["code"],
            "self_create_browser_only");
        ctx.origin = ContextOrigin::MemberKey;
        error(f.h.handle(method, request(&f), &ctx).await);
        for id in ["", "system", "agent:main", "ai:main", "system:main"] {
            let mut ctx = f.ctx.clone(); ctx.user_id = id.into();
            assert_eq!(error(f.h.handle_self_create_member(method, request(&f), &ctx).await)["code"],
                "self_create_browser_only");
        }
    }
    for method in ["me.self_create", "me.self_create.future", "me.self_create.create.future"] {
        assert_eq!(super::super::dashboard_scope::minimum_role(method), Some(UserRole::Admin));
        error(f.h.handle(method, request(&f), &f.ctx).await);
    }
    // Deletion is enumerated but still requires a concrete target and consent.
    assert_eq!(super::super::dashboard_scope::minimum_role("me.self_create.delete"), Some(UserRole::Employee));
    assert!(super::super::gates::is_enterprise_only_method("me.self_create.delete"));
    assert!(super::super::member_contract::member_key_method("me.self_create.delete").is_none());
    error(f.h.handle("me.self_create.delete", json!({"confirm": true}), &f.ctx).await);
    assert_eq!(count(&f, "attempts"), 0);
    assert_eq!(count(&f, "refused"), 0);
}

#[test]
fn self_create_member_protected_mode_has_shared_alternative() {
    for method in METHODS {
        assert!(protected_mode_response(method, false).is_none());
        let frame = protected_mode_response(method, true).unwrap();
        let value = if *method == "me.self_create.status" { payload(frame) } else { error(frame) };
        assert_eq!(value["alternative"], "me.isolation.request_personal_employee");
        if *method == "me.self_create.status" {
            assert_eq!(value["available"], false);
            assert_eq!(value["reason"], "self_create_protected_mode");
        } else {
            assert_eq!(value["code"], "self_create_protected_mode");
            assert_eq!(value["message"], super::super::isolation_employee_rpc::DIRECT_CREATE_REFUSED);
        }
    }
}

#[tokio::test]
async fn self_create_member_fourth_attempt_retained_and_control_name_audited() {
    let f = fixture().await;
    let mut params = request(&f); params["display_name"] = json!("助理\n名字");
    for attempt in 1..=4 {
        let value = error(f.h.handle("me.self_create.create", params.clone(), &f.ctx).await);
        assert_eq!(value["code"], if attempt <= 3 { "self_create_name_invalid" } else { "self_create_rate_limited" });
        assert_eq!(count(&f, "attempts"), attempt);
        assert_eq!(count(&f, "refused"), attempt.min(3));
    }
    assert!(f.db.self_created_for(&f.ctx.user_id).unwrap().is_empty());
    assert_eq!(std::fs::read_dir(f.home.path().join("agents")).unwrap().count(), 0);
}

#[tokio::test]
async fn self_create_member_templates_only_open_and_summaries_only() {
    let f = fixture().await;
    let values = payload(f.h.handle("me.self_create.templates", json!({}), &f.ctx).await);
    assert_eq!(values.as_array().unwrap().len(), 1);
    assert_eq!(values[0]["skills"], json!(["note"]));
    assert_eq!(values[0]["disabled"], json!(policy::assess(&f.template, &[]).forced_off));
    assert_eq!(values[0]["tools_summary"]["allowed_count"], 1);
    assert!(values[0]["tools_summary"]["denied_count"].as_u64().unwrap() > 0);
    for secret in ["agent_toml", "soul_md", "Private role", "Private skill", "opened_by", "kept_permissions"] {
        assert!(!values.to_string().contains(secret), "{secret}");
    }
    let mut lapsed = f.template.clone(); lapsed.revision += 1;
    let path = f.home.path().join("company_templates").join(format!("{}.json", lapsed.id));
    std::fs::write(&path, serde_json::to_vec(&lapsed).unwrap()).unwrap();
    assert_eq!(payload(f.h.handle("me.self_create.templates", json!({}), &f.ctx).await), json!([]));
    assert_eq!(error(f.h.handle("me.self_create.create", request(&f), &f.ctx).await)["code"], "self_create_template_changed");
    std::fs::write(&path, serde_json::to_vec(&f.template).unwrap()).unwrap();
    f.db.close_template("admin", &f.template.id).unwrap();
    assert_eq!(payload(f.h.handle("me.self_create.templates", json!({}), &f.ctx).await), json!([]));
    let conn = rusqlite::Connection::open(f.home.path().join("users.db")).unwrap();
    f.db.open_template("admin", &f.template.id, f.template.revision as i64, &[]).unwrap();
    conn.execute("UPDATE member_template_openings SET kept_permissions='[\"unknown\"]'", []).unwrap();
    assert_eq!(payload(f.h.handle("me.self_create.templates", json!({}), &f.ctx).await), json!([]));
}

#[tokio::test]
async fn self_create_member_creation_list_status_and_company_privacy() {
    let f = fixture().await;
    let before = payload(f.h.handle("me.self_create.status", json!({}), &f.ctx).await);
    assert_eq!(before, json!({"available": true, "limit": 1, "used": 0, "remaining": 1, "company_seats_full": false}));
    let mut params = request(&f);
    params["agent_name"] = json!("chosen-name");
    params["owner_user_id"] = json!("someone-else");
    params["permissions"] = json!({"can_create_agents": true});
    let created = payload(f.h.handle("me.self_create.create", params, &f.ctx).await);
    assert_eq!(created["display_name"], "我的助理🦀");
    let name = created["agent_name"].as_str().unwrap();
    let suffix = name.strip_prefix("sc-").unwrap();
    assert_eq!(suffix.len(), 8);
    assert!(suffix.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
    assert_eq!(count(&f, "created"), 1);
    assert_eq!(f.db.self_created_for(&f.ctx.user_id).unwrap()[0].agent_name, name);
    assert!(!f.home.path().join("agents/chosen-name").exists());
    let config: toml::Table = std::fs::read_to_string(f.home.path().join("agents").join(name).join("agent.toml"))
        .unwrap().parse().unwrap();
    assert_eq!(config["permissions"]["can_create_agents"].as_bool(), Some(false));
    let list = payload(f.h.handle("me.self_create.list", json!({"owner_user_id": "other"}), &f.ctx).await);
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["agent_name"], name);
    assert_eq!(list[0]["template_name"], f.template.name);
    assert_eq!(list[0]["status"], "active");
    f.h.set_agent_cap_fixture(Some(1)).await;
    let full = error(f.h.handle("me.self_create.create", request(&f), &f.ctx).await);
    assert_eq!(full["code"], "self_create_company_full");
    assert!(!full.to_string().contains(name));
    assert!(!full.to_string().contains("seat_holders"));
    let status = payload(f.h.handle("me.self_create.status", json!({}), &f.ctx).await);
    assert_eq!(status["used"], 1);
    assert_eq!(status["remaining"], 0);
    assert_eq!(status["company_seats_full"], true);
    let other = f.db.create_user("other@test.invalid", "Other", "password123", UserRole::Manager).unwrap();
    let mut ctx = f.db.live_user_context(&other.id).unwrap().unwrap(); ctx.origin = ContextOrigin::DashboardSession;
    assert_eq!(payload(f.h.handle("me.self_create.list", json!({"owner_user_id": f.ctx.user_id}), &ctx).await), json!([]));
    let other_full = error(f.h.handle("me.self_create.create", request(&f), &ctx).await);
    assert_eq!(other_full["code"], "self_create_company_full");
    for private in [name, "我的助理", f.ctx.user_id.as_str(), "seat_holders"] {
        assert!(!other_full.to_string().contains(private), "{private}");
    }
    std::fs::write(f.home.path().join("config.toml"), "[member_self_create]\nenabled=false\n").unwrap();
    assert_eq!(payload(f.h.handle("me.self_create.list", json!({}), &f.ctx).await), list);
    assert_eq!(payload(f.h.handle("me.self_create.status", json!({}), &f.ctx).await)["reason"], "self_create_disabled");
    assert_eq!(error(f.h.handle("me.self_create.templates", json!({}), &f.ctx).await)["code"], "self_create_disabled");
}

#[tokio::test]
async fn self_create_member_fresh_identity_edition_and_config_fail_closed() {
    let mut f = fixture().await;
    f.db.set_user_status(&f.ctx.user_id, UserStatus::Suspended).unwrap();
    for method in METHODS {
        assert_eq!(error(f.h.handle_self_create_member(method, request(&f), &f.ctx).await)["code"], "self_create_ineligible");
        error(f.h.handle(method, request(&f), &f.ctx).await);
    }
    f.db.set_user_status(&f.ctx.user_id, UserStatus::Active).unwrap();
    // Suspension revokes the old credential; model a fresh dashboard login.
    f.ctx = f.db.live_user_context(&f.ctx.user_id).unwrap().unwrap();
    f.ctx.origin = ContextOrigin::DashboardSession;
    f.h.set_test_edition(Some(duduclaw_core::EditionProfile::Personal)).await;
    for method in METHODS {
        assert_eq!(error(f.h.handle(method, request(&f), &f.ctx).await)["code"], "enterprise_edition_required");
    }
    f.h.set_test_edition(Some(duduclaw_core::EditionProfile::Enterprise)).await;
    std::fs::write(f.home.path().join("config.toml"), "invalid [").unwrap();
    assert_eq!(error(f.h.handle("me.self_create.create", request(&f), &f.ctx).await)["code"], "self_create_disabled");
    assert_eq!(count(&f, "attempts"), 0);
}

#[tokio::test]
async fn self_create_member_admin_password_and_missing_identity_refused() {
    let f = fixture().await;
    let admin = f.db.create_user("admin@test.invalid", "Admin", "password123", UserRole::Admin).unwrap();
    let mut admin_ctx = f.db.live_user_context(&admin.id).unwrap().unwrap();
    admin_ctx.origin = ContextOrigin::DashboardSession;
    let mut missing = f.ctx.clone(); missing.user_id = "missing-member".into();
    let conn = rusqlite::Connection::open(f.home.path().join("users.db")).unwrap();
    conn.execute("UPDATE users SET must_change_password=1 WHERE id=?1", [&f.ctx.user_id]).unwrap();
    for ctx in [&f.ctx, &admin_ctx, &missing] {
        for method in METHODS {
            assert_eq!(error(f.h.handle_self_create_member(method, request(&f), ctx).await)["code"],
                "self_create_ineligible");
        }
    }
    assert_eq!(count(&f, "attempts"), 0);
    assert_eq!(count(&f, "refused"), 0);
}

#[test]
fn self_create_member_seat_error_conversion_discards_private_fields() {
    let refusal = json!({"code": duduclaw_core::agent_seats::SEAT_LIMIT_ERROR_CODE,
        "seat_holders": [{"id": "private-agent"}], "message": "private-agent"});
    assert_eq!(super::super::agents_basic::member_seat_refusal_code(&refusal), "self_create_company_full");
    assert_eq!(super::super::agents_basic::member_seat_refusal_code(&json!({"message": "private-agent"})), "self_create_retry");
}

async fn delete_target(f: &Fixture) -> String {
    payload(f.h.handle("me.self_create.create", request(f), &f.ctx).await)["agent_name"]
        .as_str().unwrap().to_owned()
}

#[tokio::test]
async fn self_create_delete_invalid_settings_has_no_side_effects() {
    for damage in ["missing", "unreadable", "malformed"] {
        let f = fixture().await;
        let agent = delete_target(&f).await;
        let profile = f.home.path().join("agents").join(&agent).join("agent.toml");
        let before = std::fs::read(&profile).unwrap();
        let seats = duduclaw_core::agent_seats::seat_holders(f.home.path()).unwrap().len();
        let audits = f.db.query_audit_log(None, None, 1000).unwrap().len();
        let config = f.home.path().join("config.toml");
        std::fs::remove_file(&config).unwrap();
        match damage {
            "unreadable" => std::fs::create_dir(&config).unwrap(),
            "malformed" => std::fs::write(&config, "[member_self_create\n").unwrap(),
            _ => {},
        }
        assert_eq!(error(f.h.handle("me.self_create.delete",
            json!({"agent_name":agent,"confirm":true}), &f.ctx).await)["code"], "self_create_retry");
        assert_eq!(std::fs::read(&profile).unwrap(), before);
        assert_eq!(duduclaw_core::agent_seats::seat_holders(f.home.path()).unwrap().len(), seats);
        assert!(f.db.self_created_for(&f.ctx.user_id).unwrap()[0].deleted_at.is_none());
        assert_eq!(f.db.query_audit_log(None, None, 1000).unwrap().len(), audits);
        assert!(!duduclaw_core::employee_incarnation::cleanup_pending(f.home.path(), &agent).unwrap());
    }
}

#[tokio::test]
async fn self_create_delete_standing_send_failure_runs_every_cleanup_and_fences_recreation() {
    for failure in ["corrupt_approvals", "journal"] {
        let f = fixture().await;
        let agent = delete_target(&f).await;
        let (key, credentials) = deletion_credentials(&f, &agent);
        let history = f.home.path().join("agent_file_history").join(&agent);
        std::fs::create_dir_all(&history).unwrap();
        std::fs::write(history.join("retained"), "old incarnation").unwrap();
        // Reproduce a crash after the file/SQL commit and before cleanup. The
        // normal file publication already invalidates grants, so inject the
        // store failure at this post-commit boundary, not before publication.
        {
            let seat = duduclaw_core::agent_seats::SeatAdmission::acquire(f.home.path()).unwrap();
            let _org = duduclaw_core::org_store::lock_org_mutations(f.home.path()).unwrap();
            duduclaw_core::employee_incarnation::mark_cleanup_pending(f.home.path(), &agent).unwrap();
            let profile = f.home.path().join("agents").join(&agent).join("agent.toml");
            let mut table: toml::Table = std::fs::read_to_string(&profile).unwrap().parse().unwrap();
            super::super::offboard_freeze_table(&mut table, "deleted").unwrap();
            f.db.delete_self_created_under(duduclaw_auth::self_create::SelfCreateDeleteActor::Member(&f.ctx),
                &agent, &seat, || std::fs::write(&profile, toml::to_string(&table).unwrap()).map_err(|e| e.to_string()),
                || panic!("deletion should commit")).unwrap();
        }
        let approvals = duduclaw_core::private_sqlite::approvals_db_path(f.home.path());
        let journal = crate::fs_safe::sqlite::database_path(f.home.path(), "standing_send_lifecycle.db");
        if failure == "corrupt_approvals" {
            crate::fs_safe::sqlite::ensure_private_directory_for_tests(f.home.path());
            std::fs::write(&approvals, "corrupt approval ledger").unwrap();
            duduclaw_core::platform::set_owner_only(&approvals).unwrap();
        } else {
            drop(crate::approval::ApprovalBroker::open(f.home.path()).unwrap());
            let conn = rusqlite::Connection::open(&approvals).unwrap();
            conn.execute("INSERT INTO standing_send_grants
                (grant_id,owner_user_id,agent_id,tool,sender_account,source_kind,source_id,source_revision_hash,
                 recipients_json,subject_mode,subject_value,daily_cap,created_from_approval_id,created_at,
                 expires_at,state,policy_revision)
                VALUES ('old-grant',?1,?2,'mail_send','sender@test.invalid','cron','old-cron','hash',
                 '{\"to\":[\"recipient@test.invalid\"],\"cc\":[],\"bcc\":[]}', 'exact','subject',1,'sample',
                 '2026-12-01T00:00:00Z','2026-12-31T00:00:00Z','active','revision')",
                rusqlite::params![f.ctx.user_id, agent]).unwrap();
            // Create the protected parent through the real opener before
            // replacing the journal with an unreadable directory on Windows.
            crate::approval::standing_send::lifecycle::ensure_journal_for_tests(f.home.path()).unwrap();
            std::fs::remove_file(&journal).unwrap();
            std::fs::create_dir(&journal).unwrap();
        }
        let params = json!({"agent_name":agent,"confirm":true});
        let response = payload(f.h.handle("me.self_create.delete", params.clone(), &f.ctx).await);
        assert_eq!(response["warning"], "self_create_cleanup_pending");
        assert!(!credentials.exists());
        assert!(!history.exists());
        assert!(duduclaw_auth::mcp_keys::McpKeyStore::open(f.home.path()).unwrap()
            .get_any(&key).unwrap().deleted_at.is_some());
        assert!(duduclaw_core::employee_incarnation::cleanup_pending(f.home.path(), &agent).unwrap());
        // Remove the retained profile from the name's location to prove the
        // durable fence, rather than an existing directory, blocks creation.
        let dir = f.home.path().join("agents").join(&agent);
        let saved = f.home.path().join("deleted-profile");
        std::fs::rename(&dir, &saved).unwrap();
        error(f.h.handle_agents_create(json!({"name":agent,"role":"specialist"})).await);
        assert!(!dir.exists());
        std::fs::rename(&saved, &dir).unwrap();
        if failure == "corrupt_approvals" { std::fs::remove_file(&approvals).unwrap(); }
        else { std::fs::remove_dir(&journal).unwrap(); }
        assert_eq!(payload(f.h.handle("me.self_create.delete", params, &f.ctx).await), json!({"deleted":true}));
        assert!(!duduclaw_core::employee_incarnation::cleanup_pending(f.home.path(), &agent).unwrap());
        if failure == "journal" {
            let conn = rusqlite::Connection::open(&approvals).unwrap();
            let state: String = conn.query_row("SELECT state FROM standing_send_grants WHERE grant_id='old-grant'",
                [], |row| row.get(0)).unwrap();
            assert_eq!(state, "suspended");
        }
        std::fs::rename(&dir, &saved).unwrap();
        payload(f.h.handle_agents_create(json!({"name":agent,"role":"specialist"})).await);
        assert!(dir.join("agent.toml").is_file());
    }
}

#[tokio::test]
async fn self_create_delete_confirm_quota_and_disabled_switch() {
    let f = fixture().await;
    let agent = delete_target(&f).await;
    let path = f.home.path().join("agents").join(&agent).join("agent.toml");
    let original = std::fs::read_to_string(&path).unwrap();
    for confirm in [Value::Null, json!(false), json!("true"), json!(1)] {
        let params = json!({"agent_name": agent, "confirm": confirm});
        assert_eq!(error(f.h.handle("me.self_create.delete", params, &f.ctx).await)["code"],
            "self_create_confirm_required");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    }
    assert_eq!(error(f.h.handle("me.self_create.delete", json!({"agent_name": agent}), &f.ctx).await)["code"],
        "self_create_confirm_required");
    // Neither archive nor the old Admin delete RPC is available to members.
    error(f.h.handle("agents.archive", json!({"agent_id": agent}), &f.ctx).await);
    error(f.h.handle("agents.remove", json!({"agent_id": agent, "confirm": true}), &f.ctx).await);
    std::fs::write(f.home.path().join("config.toml"), "[member_self_create]\nenabled=false\n").unwrap();
    f.h.set_agent_cap_fixture(Some(1)).await;
    assert_eq!(payload(f.h.handle("me.self_create.delete", json!({"agent_name": agent, "confirm": true}), &f.ctx).await),
        json!({"deleted": true}));
    let table: toml::Table = std::fs::read_to_string(&path).unwrap().parse().unwrap();
    assert_eq!(table["agent"]["status"].as_str(), Some("deleted"));
    assert_eq!(table["heartbeat"]["enabled"].as_bool(), Some(false));
    assert_eq!(table["evolution"]["enabled"].as_bool(), Some(false));
    assert!(f.h.registry.read().await.get(&agent).is_none());
    assert!(f.db.self_created_for(&f.ctx.user_id).unwrap()[0].deleted_at.is_some());
    assert!(f.db.self_create_name_used(&agent).unwrap());
    assert!(duduclaw_core::agent_seats::seat_holders(f.home.path()).unwrap().is_empty());
    let status = payload(f.h.handle("me.self_create.status", json!({}), &f.ctx).await);
    assert_eq!(status["used"], 0);
    assert_eq!(status["remaining"], 1);
    assert_eq!(status["company_seats_full"], false);
    assert_eq!(payload(f.h.handle("me.self_create.list", json!({}), &f.ctx).await)[0]["status"], "deleted");
    assert_eq!(payload(f.h.handle("me.self_create.delete", json!({"agent_name": agent, "confirm": true}), &f.ctx).await),
        json!({"deleted": true}));
    assert_eq!(f.db.query_audit_log(Some(&f.ctx.user_id), Some("self_create.agent_deleted"), 10).unwrap().len(), 1);
    std::fs::write(f.home.path().join("config.toml"), "[member_self_create]\nenabled=true\n").unwrap();
    let next = delete_target(&f).await;
    assert_ne!(next, agent);
}

#[tokio::test]
async fn self_create_delete_rejects_other_avatar_shared_and_missing_owner() {
    let f = fixture().await;
    let agent = delete_target(&f).await;
    let path = f.home.path().join("agents").join(&agent).join("agent.toml");
    let original = std::fs::read_to_string(&path).unwrap();
    let other = f.db.create_user("deleter@test.invalid", "Other", "password123", UserRole::Employee).unwrap();
    let mut other_ctx = f.db.live_user_context(&other.id).unwrap().unwrap();
    other_ctx.origin = ContextOrigin::DashboardSession;
    let params = json!({"agent_name": agent, "confirm": true});
    let denied = error(f.h.handle("me.self_create.delete", params.clone(), &other_ctx).await);
    assert!(!denied.to_string().contains(&agent));
    let conn = rusqlite::Connection::open(f.home.path().join("users.db")).unwrap();
    conn.execute("UPDATE users SET avatar_agent_id=?1 WHERE id=?2", rusqlite::params![agent, f.ctx.user_id]).unwrap();
    error(f.h.handle("me.self_create.delete", params.clone(), &f.ctx).await);
    conn.execute("UPDATE users SET avatar_agent_id=NULL WHERE id=?1", [&f.ctx.user_id]).unwrap();
    // A self-create record alone never turns a shared employee into Personal.
    std::fs::create_dir(f.home.path().join("agents/shared")).unwrap();
    std::fs::write(f.home.path().join("agents/shared/agent.toml"), original.replace(&agent, "shared")).unwrap();
    conn.execute("INSERT INTO member_self_created_agents
        (agent_name, owner_user_id, template_key, template_revision, created_at, deleted_at)
        SELECT 'shared', owner_user_id, template_key, template_revision, created_at, NULL
        FROM member_self_created_agents WHERE agent_name=?1", [&agent]).unwrap();
    f.db.bind_agent(&f.ctx.user_id, "shared", AccessLevel::Owner).unwrap();
    error(f.h.handle("me.self_create.delete", json!({"agent_name":"shared", "confirm":true}), &f.ctx).await);
    conn.execute("DELETE FROM user_agent_bindings WHERE agent_name=?1", [&agent]).unwrap();
    error(f.h.handle("me.self_create.delete", params, &f.ctx).await);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    assert!(f.db.query_audit_log(None, Some("self_create.agent_deleted"), 10).unwrap().is_empty());
}

#[tokio::test]
async fn self_create_delete_audit_failure_leaves_file_and_quota_intact() {
    let f = fixture().await;
    let agent = delete_target(&f).await;
    let path = f.home.path().join("agents").join(&agent).join("agent.toml");
    let original = std::fs::read_to_string(&path).unwrap();
    let conn = rusqlite::Connection::open(f.home.path().join("users.db")).unwrap();
    conn.execute_batch("CREATE TRIGGER reject_delete BEFORE INSERT ON auth_audit_log
        WHEN NEW.action='self_create.agent_deleted' BEGIN SELECT RAISE(ABORT, 'audit unavailable'); END;").unwrap();
    error(f.h.handle("me.self_create.delete", json!({"agent_name": agent, "confirm": true}), &f.ctx).await);
    assert_eq!(std::fs::read_to_string(path).unwrap(), original);
    assert!(f.db.self_created_for(&f.ctx.user_id).unwrap()[0].deleted_at.is_none());
    assert_eq!(duduclaw_core::agent_seats::seat_holders(f.home.path()).unwrap().len(), 1);
}

#[tokio::test]
async fn self_create_delete_admin_departed_owner_and_current_role() {
    let f = fixture().await;
    let agent = delete_target(&f).await;
    let admin = f.db.create_user("delete-admin@test.invalid", "Admin", "password123", UserRole::Admin).unwrap();
    let mut ctx = f.db.live_user_context(&admin.id).unwrap().unwrap();
    ctx.origin = ContextOrigin::DashboardSession;
    f.db.set_user_status(&f.ctx.user_id, UserStatus::Offboarded).unwrap();
    assert_eq!(duduclaw_core::agent_seats::seat_holders(f.home.path()).unwrap().len(), 1);
    error(f.h.handle_agents_remove_as(json!({"agent_id":agent}), &ctx).await);
    f.db.update_user(&admin.id, None, Some(UserRole::Employee), None).unwrap();
    let params = json!({"agent_id":agent, "confirm":true});
    error(f.h.handle_agents_remove_as(params.clone(), &ctx).await);
    f.db.update_user(&admin.id, None, Some(UserRole::Admin), None).unwrap();
    ctx = f.db.live_user_context(&admin.id).unwrap().unwrap();
    ctx.origin = ContextOrigin::DashboardSession;
    // Direct adapter tests isolate lifecycle from the existing dispatch step-up.
    payload(f.h.handle_agents_remove_as(params, &ctx).await);
    assert!(f.db.self_created_for(&f.ctx.user_id).unwrap()[0].deleted_at.is_some());
    assert!(duduclaw_core::agent_seats::seat_holders(f.home.path()).unwrap().is_empty());
    assert_eq!(f.db.query_audit_log(Some(&admin.id), Some("self_create.agent_deleted"), 10).unwrap().len(), 1);
}

#[tokio::test]
async fn self_create_delete_commit_failure_restores_exact_profile() {
    let f = fixture().await;
    let agent = delete_target(&f).await;
    let path = f.home.path().join("agents").join(&agent).join("agent.toml");
    let original = std::fs::read_to_string(&path).unwrap();
    let conn = rusqlite::Connection::open(f.home.path().join("users.db")).unwrap();
    conn.execute_batch("CREATE TABLE deletion_parent(id INTEGER PRIMARY KEY);
        CREATE TABLE deletion_child(id INTEGER REFERENCES deletion_parent(id) DEFERRABLE INITIALLY DEFERRED);
        CREATE TRIGGER fail_delete_commit AFTER INSERT ON auth_audit_log
        WHEN NEW.action='self_create.agent_deleted' BEGIN INSERT INTO deletion_child VALUES(1); END;").unwrap();
    let generation = f.db.acl_generation().unwrap();
    let policy_epoch: i64 = conn.query_row(
        "SELECT value FROM auth_meta WHERE key='isolation_policy_epoch'", [], |row| row.get(0)).unwrap();
    error(f.h.handle("me.self_create.delete", json!({"agent_name":agent,"confirm":true}), &f.ctx).await);
    let fenced_epoch: i64 = conn.query_row(
        "SELECT value FROM auth_meta WHERE key='isolation_policy_epoch'", [], |row| row.get(0)).unwrap();
    assert!(fenced_epoch > policy_epoch, "compensation must not revive pre-deletion run authority");
    assert_eq!(std::fs::read_to_string(path).unwrap(), original);
    assert!(f.h.registry.read().await.get(&agent).is_some());
    let versions = crate::agent_files::history::list(f.home.path(), &agent, &crate::agent_files::FileKey::AgentToml);
    assert!(versions.iter().all(|v| v.source != "self_create.delete"), "failed deletion must not finalize history");
    assert!(f.db.self_created_for(&f.ctx.user_id).unwrap()[0].deleted_at.is_none());
    assert_eq!(f.db.acl_generation().unwrap(), generation);
    assert!(f.db.query_audit_log(None, Some("self_create.agent_deleted"), 10).unwrap().is_empty());
    assert_eq!(duduclaw_core::agent_seats::seat_holders(f.home.path()).unwrap().len(), 1);
}

#[tokio::test]
async fn self_create_delete_main_unknown_status_and_missing_store_refused() {
    let f = fixture().await;
    let agent = delete_target(&f).await;
    let path = f.home.path().join("agents").join(&agent).join("agent.toml");
    let original = std::fs::read_to_string(&path).unwrap();
    let params = json!({"agent_name":agent,"confirm":true});
    for (key, value) in [("role", "main"), ("status", "future-status")] {
        let mut table: toml::Table = original.parse().unwrap();
        table.get_mut("agent").unwrap().as_table_mut().unwrap().insert(key.into(), value.into());
        let text = toml::to_string(&table).unwrap();
        std::fs::write(&path, &text).unwrap();
        error(f.h.handle("me.self_create.delete", params.clone(), &f.ctx).await);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    }
    std::fs::write(&path, &original).unwrap();
    let conn = rusqlite::Connection::open(f.home.path().join("users.db")).unwrap();
    conn.execute_batch("DROP TABLE member_self_created_agents").unwrap();
    error(f.h.handle("me.self_create.delete", params, &f.ctx).await);
    let admin = f.db.create_user("missing-store-admin@test.invalid", "Admin", "password123", UserRole::Admin).unwrap();
    let mut ctx = f.db.live_user_context(&admin.id).unwrap().unwrap();
    ctx.origin = ContextOrigin::DashboardSession;
    error(f.h.handle_agents_remove_as(json!({"agent_id":agent,"confirm":true}), &ctx).await);
    assert_eq!(std::fs::read_to_string(path).unwrap(), original);
}

#[tokio::test]
async fn self_create_delete_retries_deleted_profile_with_pending_record() {
    let f = fixture().await;
    let agent = delete_target(&f).await;
    let path = f.home.path().join("agents").join(&agent).join("agent.toml");
    let mut table: toml::Table = std::fs::read_to_string(&path).unwrap().parse().unwrap();
    super::super::offboard_freeze_table(&mut table, "deleted").unwrap();
    let crashed = toml::to_string(&table).unwrap();
    std::fs::write(&path, &crashed).unwrap();
    assert!(f.db.self_created_for(&f.ctx.user_id).unwrap()[0].deleted_at.is_none());
    let params = json!({"agent_name":agent,"confirm":true});
    assert_eq!(payload(f.h.handle("me.self_create.delete", params.clone(), &f.ctx).await),
        json!({"deleted":true}));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), crashed);
    assert!(f.db.self_created_for(&f.ctx.user_id).unwrap()[0].deleted_at.is_some());
    assert_eq!(f.db.query_audit_log(None, Some("self_create.agent_deleted"), 10).unwrap().len(), 1);
    assert!(f.h.registry.read().await.get(&agent).is_none());
    let trash = f.home.path().join("agent_file_history/_trash");
    let retired = std::fs::read_dir(trash).unwrap().map(|entry| entry.unwrap().path())
        .find(|path| path.file_name().unwrap().to_string_lossy().starts_with(&format!("{agent}-"))).unwrap();
    let index = retired.join(crate::agent_files::FileKey::AgentToml.history_dir()).join("index.jsonl");
    let versions: Vec<crate::agent_files::history::VersionEntry> = std::fs::read_to_string(index).unwrap()
        .lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    assert!(versions.iter().any(|v| v.source == "self_create.delete" && !v.provisional));
    assert_eq!(payload(f.h.handle("me.self_create.delete", params, &f.ctx).await), json!({"deleted": true}));
    assert_eq!(f.db.query_audit_log(None, Some("self_create.agent_deleted"), 10).unwrap().len(), 1);
}

fn deletion_credentials(f: &Fixture, agent: &str) -> (String, std::path::PathBuf) {
    use duduclaw_auth::mcp_keys::{Expiry, KeyBinding, McpKeyStore, NewMcpKey};
    let key = McpKeyStore::open(f.home.path()).unwrap().create(NewMcpKey {
        name: "deletion regression".into(), client_id: agent.into(), binding: KeyBinding::Employee,
        env: "prod".into(), scopes: vec!["memory:read".into()], expiry: Expiry::Never,
        created_by: Some("admin".into()),
    }, chrono::Utc::now()).unwrap();
    let env = json!({"API_TOKEN": "regression-test-credential"}).as_object().unwrap().clone();
    duduclaw_security::mcp_secret_store::store_mcp_env(f.home.path(), agent, "test", &env).unwrap();
    let path = f.home.path().join("secrets/mcp").join(format!("{agent}.enc"));
    assert!(path.is_file());
    (key.key.id, path)
}

#[tokio::test]
async fn self_create_delete_finalize_failure_still_revokes_keys_and_removes_credentials() {
    let f = fixture().await;
    let agent = delete_target(&f).await;
    let (key, credentials) = deletion_credentials(&f, &agent);
    crate::agent_files::history::fail_next_finalize(f.home.path(), &agent, &crate::agent_files::FileKey::AgentToml);
    let response = payload(f.h.handle("me.self_create.delete", json!({"agent_name":agent,"confirm":true}), &f.ctx).await);
    assert_eq!(response["deleted"], true);
    assert_eq!(response["warning"], "self_create_cleanup_pending", "injected post-commit failure reached");
    assert!(f.db.self_created_for(&f.ctx.user_id).unwrap()[0].deleted_at.is_some());
    assert!(duduclaw_auth::mcp_keys::McpKeyStore::open(f.home.path()).unwrap().get_any(&key).unwrap().deleted_at.is_some());
    assert!(!credentials.exists());
    assert!(f.h.registry.read().await.get(&agent).is_none());
    assert!(!f.home.path().join("agent_file_history").join(&agent).exists());
    let retired = std::fs::read_dir(f.home.path().join("agent_file_history/_trash")).unwrap()
        .next().unwrap().unwrap().path();
    let index = retired.join(crate::agent_files::FileKey::AgentToml.history_dir()).join("index.jsonl");
    let rows: Vec<crate::agent_files::history::VersionEntry> = std::fs::read_to_string(index).unwrap()
        .lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    assert!(!rows.is_empty());
    assert!(rows.iter().all(|row| !row.provisional), "retirement reconciles provisional history");
}

#[tokio::test]
async fn self_create_delete_committed_retry_completes_partial_cleanup() {
    for admin_retry in [false, true] {
        let f = fixture().await;
        let agent = delete_target(&f).await;
        let (key, credentials) = deletion_credentials(&f, &agent);
        let saved = credentials.with_extension("saved");
        std::fs::rename(&credentials, &saved).unwrap();
        std::fs::create_dir(&credentials).unwrap(); // remove_file fails after the DB commit.
        let params = json!({"agent_name":agent,"confirm":true});
        let response = payload(f.h.handle("me.self_create.delete", params.clone(), &f.ctx).await);
        assert_eq!(response["deleted"], true);
        assert_eq!(response["warning"], "self_create_cleanup_pending");
        assert!(f.db.self_created_for(&f.ctx.user_id).unwrap()[0].deleted_at.is_some());
        assert!(duduclaw_auth::mcp_keys::McpKeyStore::open(f.home.path()).unwrap().get_any(&key).unwrap().deleted_at.is_some());
        std::fs::remove_dir(&credentials).unwrap();
        std::fs::rename(&saved, &credentials).unwrap();
        // No history directory remains. Retry must not republish or write history.
        let history = f.home.path().join("agent_file_history").join(&agent);
        assert!(!history.exists());
        if admin_retry {
            let admin = f.db.create_user("retry-admin@test.invalid", "Admin", "password123", UserRole::Admin).unwrap();
            let mut ctx = f.db.live_user_context(&admin.id).unwrap().unwrap();
            ctx.origin = ContextOrigin::DashboardSession;
            f.db.set_user_status(&f.ctx.user_id, UserStatus::Offboarded).unwrap();
            let params = json!({"agent_id":agent,"confirm":true});
            f.db.update_user(&admin.id, None, Some(UserRole::Employee), None).unwrap();
            error(f.h.handle_agents_remove_as(params.clone(), &ctx).await);
            assert!(credentials.exists(), "stale Admin cannot resume cleanup");
            f.db.update_user(&admin.id, None, Some(UserRole::Admin), None).unwrap();
            payload(f.h.handle_agents_remove_as(params, &ctx).await);
        } else {
            let other = f.db.create_user("retry-other@test.invalid", "Other", "password123", UserRole::Employee).unwrap();
            let mut ctx = f.db.live_user_context(&other.id).unwrap().unwrap();
            ctx.origin = ContextOrigin::DashboardSession;
            error(f.h.handle("me.self_create.delete", params.clone(), &ctx).await);
            assert!(credentials.exists(), "another member cannot resume cleanup");
            assert_eq!(payload(f.h.handle("me.self_create.delete", params.clone(), &f.ctx).await), json!({"deleted":true}));
            assert_eq!(payload(f.h.handle("me.self_create.delete", params, &f.ctx).await), json!({"deleted":true}));
        }
        assert!(!credentials.exists());
        assert!(!history.exists());
        assert_eq!(f.db.query_audit_log(None, Some("self_create.agent_deleted"), 10).unwrap().len(), 1);
    }
}

#[tokio::test]
async fn self_create_delete_key_failure_does_not_skip_credentials_and_retry_revokes() {
    let f = fixture().await;
    let agent = delete_target(&f).await;
    let (key, credentials) = deletion_credentials(&f, &agent);
    let conn = rusqlite::Connection::open(duduclaw_core::mcp_key_store::store_path(f.home.path())).unwrap();
    // A competing writer blocks revocation without violating the pinned schema.
    conn.execute_batch("BEGIN IMMEDIATE").unwrap();
    let params = json!({"agent_name":agent,"confirm":true});
    let response = payload(f.h.handle("me.self_create.delete", params.clone(), &f.ctx).await);
    assert_eq!(response["deleted"], true);
    assert_eq!(response["warning"], "self_create_cleanup_pending");
    assert!(!credentials.exists(), "key revocation failure must not skip credential removal");
    assert!(!f.home.path().join("agent_file_history").join(&agent).exists());
    conn.execute_batch("ROLLBACK").unwrap();
    assert!(duduclaw_auth::mcp_keys::McpKeyStore::open(f.home.path()).unwrap().get_any(&key).unwrap().deleted_at.is_none());
    assert_eq!(payload(f.h.handle("me.self_create.delete", params, &f.ctx).await), json!({"deleted":true}));
    assert!(duduclaw_auth::mcp_keys::McpKeyStore::open(f.home.path()).unwrap().get_any(&key).unwrap().deleted_at.is_some());
    assert_eq!(f.db.query_audit_log(None, Some("self_create.agent_deleted"), 10).unwrap().len(), 1);
}

#[tokio::test]
async fn self_create_delete_committed_retry_refuses_recreated_incarnation_without_cleanup() {
    let f = fixture().await;
    let agent = delete_target(&f).await;
    let params = json!({"agent_name":agent,"confirm":true});
    payload(f.h.handle("me.self_create.delete", params.clone(), &f.ctx).await);
    // Reproduce MCP agent_remove's org-locked move and authority removal.
    {
        let org = duduclaw_core::org_store::lock_org_mutations(f.home.path()).unwrap();
        let trash = f.home.path().join("agents/_trash");
        std::fs::create_dir_all(&trash).unwrap();
        std::fs::rename(f.home.path().join("agents").join(&agent), trash.join(&agent)).unwrap();
        duduclaw_core::org_store::remove(&org, &agent).unwrap();
    }
    payload(f.h.handle_agents_create(json!({"name":agent,"role":"specialist"})).await);
    let conn = rusqlite::Connection::open(f.home.path().join("users.db")).unwrap();
    let old_nonce: String = conn.query_row("SELECT employee_nonce FROM member_self_created_agents WHERE agent_name=?1",
        [&agent], |row| row.get(0)).unwrap();
    assert_ne!(duduclaw_core::employee_incarnation::read(&conn, &agent).unwrap().as_deref(), Some(old_nonce.as_str()));
    let (key, credentials) = deletion_credentials(&f, &agent);
    let credentials_before = std::fs::read(&credentials).unwrap();
    let history = f.home.path().join("agent_file_history").join(&agent);
    std::fs::create_dir_all(&history).unwrap();
    std::fs::write(history.join("new-incarnation"), "new history").unwrap();
    let mut kb = duduclaw_knowledge::schema::open_home(f.home.path()).unwrap();
    duduclaw_knowledge::agent_own::create(&mut kb, &duduclaw_knowledge::agent_own::NewOwn {
        agent_id: &agent, display_name: "Replacement", sensitivity: None, share_chat_users: false,
        created_by: &f.ctx.user_id, readers: vec![],
    }, &duduclaw_knowledge::limits::KnowledgeConfig::from_home(f.home.path())).unwrap();
    let own_before = duduclaw_knowledge::agent_own::get(&kb, &agent).unwrap().unwrap();
    assert!(own_before.archived_at.is_none());
    let profile = f.home.path().join("agents").join(&agent).join("agent.toml");
    let profile_before = std::fs::read(&profile).unwrap();
    let old_audits = f.db.query_audit_log(None, Some("self_create.agent_deleted"), 10).unwrap().len();
    let refused = error(f.h.handle("me.self_create.delete", params, &f.ctx).await);
    assert_eq!(refused["code"], "self_create_ineligible");
    assert_eq!(refused, error(f.h.handle("me.self_create.delete",
        json!({"agent_name":"sc-unknown","confirm":true}), &f.ctx).await));
    // Admin cleanup retries are bound to the same incarnation too.
    let admin = f.db.create_user("incarnation-admin@test.invalid", "Admin", "password123", UserRole::Admin).unwrap();
    let ctx = f.db.live_user_context(&admin.id).unwrap().unwrap();
    assert_eq!(error(f.h.handle_agents_remove_as(json!({"agent_id":agent,"confirm":true}), &ctx).await),
        json!("self_create_ineligible"));
    assert_eq!(std::fs::read(&credentials).unwrap(), credentials_before);
    assert!(duduclaw_auth::mcp_keys::McpKeyStore::open(f.home.path()).unwrap().get_any(&key).unwrap().deleted_at.is_none());
    assert_eq!(std::fs::read_to_string(history.join("new-incarnation")).unwrap(), "new history");
    assert_eq!(duduclaw_knowledge::agent_own::get(&kb, &agent).unwrap().unwrap(), own_before);
    assert_eq!(std::fs::read(&profile).unwrap(), profile_before);
    assert_eq!(f.db.query_audit_log(None, Some("self_create.agent_deleted"), 10).unwrap().len(), old_audits);
}
