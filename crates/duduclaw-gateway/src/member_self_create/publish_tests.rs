use super::policy::{self, PolicyContext, VerifiedAgentToml, staging::{self, RevisionWriter}};
use crate::{company_templates as company, google_signin::avatar::AvatarCreation, handlers::MethodHandler};
use duduclaw_auth::{acl::ContextOrigin, self_create::TemplateOpening, UserDb, UserContext, UserRole, JwtConfig};
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::Path, sync::Arc};

struct Fixture {
    home: tempfile::TempDir, h: MethodHandler, db: Arc<UserDb>, ctx: UserContext,
    template: company::CompanyTemplate, opening: TemplateOpening,
}

async fn fixture() -> Fixture {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.toml"), "[member_self_create]\nenabled=true\n").unwrap();
    std::fs::create_dir(home.path().join("agents")).unwrap();
    let db = Arc::new(UserDb::new(&home.path().join("users.db")).unwrap());
    let member = db.create_user("member@test.invalid", "Member", "password123", UserRole::Employee).unwrap();
    let mut ctx = db.live_user_context(&member.id).unwrap().unwrap();
    ctx.origin = ContextOrigin::DashboardSession;
    let mut table: toml::Table = include_str!("../../../../templates/evaluator/agent.toml").parse().unwrap();
    table.entry("capabilities").or_insert_with(|| toml::Value::Table(toml::Table::new()))
        .as_table_mut().unwrap().insert("allowed_tools".into(), toml::Value::Array(vec!["Read".into()]));
    let template = company::create(home.path(), "自建範本", "測試", &toml::to_string(&table).unwrap(),
        "# Role", "", BTreeMap::new(), false, vec![]).unwrap();
    db.open_template("admin", &template.id, template.revision as i64, &[]).unwrap();
    let opening = db.openings().unwrap().remove(0);
    let h = MethodHandler::new(home.path().into()).await;
    h.set_user_db(db.clone(), Arc::new(JwtConfig::new(b"self-create-publish-secret-12345678"))).await;
    h.set_test_edition(Some(duduclaw_core::EditionProfile::Enterprise)).await;
    h.set_agent_cap_fixture(Some(0)).await;
    Fixture { home, h, db, ctx, template, opening }
}

fn context<'a>(f: &'a Fixture, name: &'a str, reports: Option<&'a str>) -> PolicyContext<'a> {
    PolicyContext { template: &f.template, opening_revision: f.opening.revision,
        kept_permissions: &f.opening.kept_permissions, agent_name: name, display_name: "同仁助理🦀",
        reports_to: reports, account_pool: &[], monthly_limit_cents: policy::DEFAULT_MONTHLY_LIMIT_CENTS }
}
fn verified(ctx: &PolicyContext<'_>) -> VerifiedAgentToml {
    let table = policy::apply(ctx.template.agent_toml.parse().unwrap(), ctx).unwrap();
    policy::verify_final(toml::to_string(&table).unwrap(), ctx).unwrap()
}
fn request(f: &Fixture) -> Value { json!({"template_id": format!("company:{}", f.template.id),
    "revision": f.opening.revision, "display_name": "同仁助理🦀"}) }
fn conn(f: &Fixture) -> rusqlite::Connection { rusqlite::Connection::open(f.home.path().join("users.db")).unwrap() }
fn absent(f: &Fixture, name: &str) {
    assert!(!f.home.path().join("agents").join(name).exists());
    assert!(!duduclaw_core::org_store::load(f.home.path()).contains(name));
    assert!(f.db.get_agent_users(name).unwrap().is_empty());
    assert!(f.db.self_created_for(&f.ctx.user_id).unwrap().is_empty());
    assert!(std::fs::read_dir(f.home.path().join("agents")).unwrap().all(|e|
        !e.unwrap().file_name().to_string_lossy().starts_with(duduclaw_core::org_store::AGENT_STAGING_PREFIX)));
}

async fn publish(f: &Fixture, name: &str, reports: Option<&str>, check: &(dyn Fn() -> Result<u8, String> + Sync)) -> Result<Value, String> {
    let ctx = context(f, name, reports);
    f.h.publish_self_create_template(AvatarCreation::MemberSelfCreate { member: &f.ctx.user_id,
        opening: &f.opening, context: &ctx, policy_check: check }, None).await
}

#[tokio::test]
async fn self_create_publish_refuses_pending_cleanup_until_completed() {
    let f = fixture().await;
    duduclaw_core::employee_incarnation::mark_cleanup_pending(f.home.path(), "sc-pending").unwrap();
    assert!(publish(&f, "sc-pending", None, &|| Ok(1)).await.is_err());
    absent(&f, "sc-pending");
    duduclaw_core::employee_incarnation::complete_cleanup(f.home.path(), "sc-pending").unwrap();
    assert!(publish(&f, "sc-pending", None, &|| Ok(1)).await.is_ok());
}

#[tokio::test]
async fn self_create_publish_parallel_limit_one_and_company_full_no_residue() {
    let f = fixture().await;
    let params = request(&f);
    let (a, b) = tokio::join!(f.h.create_member_employee(&params, &f.ctx), f.h.create_member_employee(&params, &f.ctx));
    assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1, "{a:?} {b:?}");
    assert!(a == Err("self_create_member_limit".into()) || b == Err("self_create_member_limit".into()));
    assert_eq!(f.db.self_created_for(&f.ctx.user_id).unwrap().len(), 1);
    assert_eq!(std::fs::read_dir(f.home.path().join("agents")).unwrap().count(), 1);
    f.h.set_agent_cap_fixture(Some(1)).await;
    assert_eq!(publish(&f, "sc-full", None, &|| Ok(1)).await, Err("self_create_company_full".into()));
    assert!(!f.home.path().join("agents/sc-full").exists());
    assert!(!duduclaw_core::org_store::load(f.home.path()).contains("sc-full"));
    let error = f.h.create_member_employee(&params, &f.ctx).await.unwrap_err();
    assert_eq!(error, "self_create_company_full");
    assert!(!error.contains("seat_holders"));
}

#[tokio::test]
async fn self_create_publish_disabled_in_transaction_cleans_stage() {
    let f = fixture().await;
    let check = || {
        std::fs::write(f.home.path().join("config.toml"), "[member_self_create]\nenabled=false\n").unwrap();
        Err("self_create_disabled".into())
    };
    assert_eq!(publish(&f, "sc-disabled", None, &check).await, Err("self_create_disabled".into()));
    absent(&f, "sc-disabled");
}

#[tokio::test]
async fn self_create_publish_revision_changes_abort_and_clear_org() {
    for change_template in [false, true] {
        let f = fixture().await;
        if change_template {
            let mut next = f.template.clone(); next.revision += 1;
            std::fs::write(f.home.path().join("company_templates").join(format!("{}.json", next.id)),
                serde_json::to_vec(&next).unwrap()).unwrap();
        } else {
            f.db.open_template("admin", &f.template.id, f.opening.revision + 1, &[]).unwrap();
        }
        assert_eq!(publish(&f, "sc-stale", None, &|| Ok(1)).await, Err("self_create_template_changed".into()));
        absent(&f, "sc-stale");
    }
}

#[tokio::test]
async fn self_create_publish_audit_failure_after_rename_compensates() {
    let f = fixture().await;
    conn(&f).execute_batch("CREATE TRIGGER refuse_created BEFORE INSERT ON auth_audit_log
        WHEN NEW.action='self_create.agent_created' BEGIN SELECT RAISE(ABORT,'fixture'); END;").unwrap();
    assert_eq!(publish(&f, "sc-rollback", None, &|| Ok(1)).await, Err("self_create_retry".into()));
    absent(&f, "sc-rollback");
}

#[tokio::test]
async fn self_create_publish_personal_owner_reports_to_and_grant_exclusion() {
    let f = fixture().await;
    let admin = f.db.create_user("admin@test.invalid", "Admin", "password123", UserRole::Admin).unwrap();
    let manager = f.db.create_user("manager@test.invalid", "Manager", "password123", UserRole::Manager).unwrap();
    f.db.set_manager(&f.ctx.user_id, Some(&manager.id)).unwrap();
    let mut admin_ctx = f.db.live_user_context(&admin.id).unwrap().unwrap();
    admin_ctx.origin = ContextOrigin::DashboardSession;
    let avatar = f.h.create_agent_files(json!({"name":"avatar-member", "avatar_for_user":f.ctx.user_id}), Some(&admin_ctx)).await;
    assert!(matches!(avatar, crate::protocol::WsFrame::Response { ok: true, .. }), "{avatar:?}");
    let result = f.h.create_member_employee(&request(&f), &f.ctx).await.unwrap();
    let name = result["agent_name"].as_str().unwrap();
    let raw = std::fs::read_to_string(f.home.path().join("agents").join(name).join("agent.toml")).unwrap();
    let table: toml::Table = raw.parse().unwrap();
    assert_eq!(table["agent"]["reports_to"].as_str(), Some("avatar-member"));
    assert_eq!(table["agent"]["department"].as_str(), Some(""));
    assert_eq!(table["permissions"]["can_send_cross_agent"].as_bool(), Some(false));
    assert_eq!(f.db.avatar_agent(&f.ctx.user_id).unwrap().as_deref(), Some("avatar-member"));
    assert_eq!(duduclaw_auth::db::personal_agent_owner(&conn(&f), name).unwrap().as_deref(), Some(f.ctx.user_id.as_str()));
    assert!(!duduclaw_auth::org::team_grants_on(&conn(&f), &manager.id).unwrap().contains_key(name));
    // Even after an Admin places it in a department, Personal excludes grants.
    {
        let org = duduclaw_core::org_store::lock_org_mutations(f.home.path()).unwrap();
        duduclaw_core::org_store::upsert(&org, name, duduclaw_core::OrgEntry::new("avatar-member", "sales")).unwrap();
    }
    f.db.set_dept_grants(&admin.id, &manager.id, "sales", &crate::dept_grants::GrantGroup::ALL, true).unwrap();
    let mut manager_ctx = f.db.live_user_context(&manager.id).unwrap().unwrap();
    manager_ctx.origin = ContextOrigin::DashboardSession;
    crate::personal_visibility::invalidate_owner_cache(f.home.path());
    let view = crate::dept_grants::DeptGrantView::load(&f.h, &manager_ctx).await;
    assert!(!crate::dept_grants::department_grant_allows(&view, name,
        crate::dept_grants::GrantGroup::Schedules, crate::dept_grants::GrantAction::Create));
    assert_eq!(publish(&f, "sc-wrong-avatar", None, &|| Ok(2)).await, Err("self_create_retry".into()));
}

#[tokio::test]
async fn self_create_publish_writer_consumes_verified_bytes_under_revision_lock() {
    // Compile-time signature assertion: the sole writer takes ownership of the
    // opaque verified type, not &str, String, bytes or a generic conversion.
    let _writer: fn(&RevisionWriter<'_>, VerifiedAgentToml, &Path, &PolicyContext<'_>,
        &TemplateOpening, &rusqlite::Connection) -> Result<(), String> = |writer, verified, stage, ctx, opening, conn|
            writer.write_staged(verified, stage, ctx, opening, conn);
    let f = fixture().await;
    for change_revision in [false, true] {
        let ctx = context(&f, "sc-bytes", None);
        let artifact = verified(&ctx);
        let bytes = artifact.content().as_bytes().to_vec();
        let stage = tempfile::tempdir().unwrap();
        if change_revision {
            let mut next = f.template.clone(); next.revision += 1;
            std::fs::write(f.home.path().join("company_templates").join(format!("{}.json", next.id)),
                serde_json::to_vec(&next).unwrap()).unwrap();
        }
        let result = staging::with_revision(f.home.path(), &f.template.id, |writer| {
            let mut conn = conn(&f);
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
            writer.write_staged(artifact, stage.path(), &ctx, &f.opening, &tx)
        });
        if change_revision {
            assert_eq!(result, Err("self_create_template_changed".into()));
            assert_eq!(std::fs::read_dir(stage.path()).unwrap().count(), 0);
        } else {
            result.unwrap();
            assert_eq!(std::fs::read(stage.path().join("agent.toml")).unwrap(), bytes);
            assert_eq!(std::fs::read_dir(stage.path()).unwrap().count(), 1);
        }
    }
}

#[tokio::test]
async fn self_create_publish_ordered_gates_and_refusal_audit() {
    let f = fixture().await;
    let params = request(&f);
    let mut key = f.ctx.clone(); key.origin = ContextOrigin::MemberKey;
    assert_eq!(f.h.create_member_employee(&params, &key).await, Err("self_create_browser_only".into()));
    let mut invalid = params.clone(); invalid["display_name"] = "bad\u{0007}name".into();
    for _ in 0..3 {
        assert_eq!(f.h.create_member_employee(&invalid, &f.ctx).await, Err("self_create_name_invalid".into()));
    }
    assert_eq!(f.h.create_member_employee(&invalid, &f.ctx).await, Err("self_create_rate_limited".into()));
    assert_eq!(f.db.query_audit_log(Some(&f.ctx.user_id), Some("self_create.refused"), 10).unwrap().len(), 3);
    let attempts: i64 = conn(&f).query_row("SELECT COUNT(*) FROM member_self_create_attempts", [], |r| r.get(0)).unwrap();
    assert_eq!(attempts, 4);
}

#[tokio::test]
async fn self_create_publish_raw_overlays_cannot_bypass_verified_writer() {
    let f = fixture().await;
    let ctx = context(&f, "sc-verified", None);
    let expected = verified(&ctx).content().as_bytes().to_vec();
    let check = || Ok(1);
    let capability = AvatarCreation::MemberSelfCreate { member: &f.ctx.user_id,
        opening: &f.opening, context: &ctx, policy_check: &check };
    let edits = json!({"name":"sc-bypass", "agent_toml":"[capabilities]\nsystem_operator=true",
        "role":"main", "department":"sales", "reports_to":"main"});
    let blank = f.h.create_agent_files_inner(&edits, None, capability).await;
    assert!(matches!(blank, crate::protocol::WsFrame::Response { ok: false, .. }));
    let role = crate::premium_templates::AssembledRole {
        role_id: "untrusted-overlay".into(), kind: crate::premium_templates::RoleKind::Worker,
        name: "sc-bypass".into(), display_name: "Bypass".into(), trigger: String::new(),
        reports_to: "main".into(), summary: String::new(), agent_toml: "invalid".into(),
        soul_md: "overlay".into(), contract_toml: "invalid".into(), extras_dir: None,
    };
    let result = f.h.create_template_with_skills_inner(&edits, None, f.home.path(), &role.role_id,
        &role, None, false, false, &[], None, capability).await;
    assert!(matches!(result, crate::protocol::WsFrame::Response { ok: true, .. }), "{result:?}");
    assert_eq!(std::fs::read(f.home.path().join("agents/sc-verified/agent.toml")).unwrap(), expected);
    assert!(!f.home.path().join("agents/sc-bypass").exists());
}

#[tokio::test]
async fn self_create_publish_writer_rechecks_opening_after_verification() {
    let f = fixture().await;
    let ctx = context(&f, "sc-opening", None);
    let artifact = verified(&ctx);
    f.db.open_template("admin", &f.template.id, f.opening.revision, &["can_schedule_tasks".into()]).unwrap();
    let stage = tempfile::tempdir().unwrap();
    let result = staging::with_revision(f.home.path(), &f.template.id, |writer| {
        let mut conn = conn(&f);
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
        writer.write_staged(artifact, stage.path(), &ctx, &f.opening, &tx)
    });
    assert_eq!(result, Err("self_create_template_changed".into()));
    assert_eq!(std::fs::read_dir(stage.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn self_created_agents_update_refuses_widening_allows_narrowing_and_admin() {
    let f = fixture().await;
    f.h.create_member_employee(&request(&f), &f.ctx).await.unwrap();
    let name = f.db.self_created_for(&f.ctx.user_id).unwrap()[0].agent_name.clone();
    let caller = f.db.live_user_context(&f.ctx.user_id).unwrap().unwrap();
    let path = f.home.path().join("agents").join(&name).join("agent.toml");
    let original = std::fs::read_to_string(&path).unwrap();
    for mut params in [json!({"can_create_agents":true}), json!({"can_send_cross_agent":true}),
        json!({"capabilities":{"allowed_tools":["*"]}}), json!({"capabilities":{"denied_tools":[]}}),
        json!({"monthly_limit_cents":0}), json!({"monthly_limit_cents":1001})] {
        params["agent_id"] = json!(name);
        let response = f.h.handle_agents_update_as(params, Some(&caller)).await;
        assert!(matches!(response, crate::protocol::WsFrame::Response { ok: false, error: Some(ref error), .. }
            if error.to_string().contains("只能縮小")), "{response:?}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    }
    let response = f.h.handle_agents_update_as(json!({"agent_id":name,
        "monthly_limit_cents":100, "account_pool":["limited"],
        "capabilities":{"allowed_tools":["Read"]}}), Some(&caller)).await;
    assert!(matches!(response, crate::protocol::WsFrame::Response { ok: true, .. }), "{response:?}");
    let narrowed = std::fs::read_to_string(&path).unwrap();
    for mut params in [json!({"monthly_limit_cents":200}), json!({"account_pool":[]}),
        json!({"account_pool":["limited", "extra"]})] {
        params["agent_id"] = json!(name);
        let response = f.h.handle_agents_update_as(params, Some(&caller)).await;
        assert!(matches!(response, crate::protocol::WsFrame::Response { ok: false, .. }), "{response:?}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), narrowed);
    }
    let admin = f.db.create_user("update-admin@test.invalid", "Admin", "password123", UserRole::Admin).unwrap();
    let admin = f.db.live_user_context(&admin.id).unwrap().unwrap();
    let response = f.h.handle_agents_update_as(json!({"agent_id":name,
        "can_create_agents":true, "can_send_cross_agent":true, "monthly_limit_cents":2000,
        "account_pool":[], "capabilities":{"allowed_tools":["*"], "denied_tools":[]}}), Some(&admin)).await;
    assert!(matches!(response, crate::protocol::WsFrame::Response { ok: true, .. }), "{response:?}");
    let stored: toml::Table = std::fs::read_to_string(&path).unwrap().parse().unwrap();
    assert_eq!(stored["permissions"]["can_create_agents"].as_bool(), Some(true));
    assert_eq!(stored["budget"]["monthly_limit_cents"].as_integer(), Some(2000));
}

#[tokio::test]
async fn self_created_update_checks_record_by_agent_and_fails_closed_without_template() {
    let f = fixture().await;
    f.h.create_member_employee(&request(&f), &f.ctx).await.unwrap();
    let name = f.db.self_created_for(&f.ctx.user_id).unwrap()[0].agent_name.clone();
    let other = f.db.create_user("other-owner@test.invalid", "Other", "password123", UserRole::Employee).unwrap();
    // Historical creator identity is not the current caller's authority.
    // The creation record must be found by agent name, not caller user ID.
    conn(&f).execute("UPDATE member_self_created_agents SET owner_user_id=?1 WHERE agent_name=?2",
        rusqlite::params![other.id, name]).unwrap();
    let caller = f.db.live_user_context(&f.ctx.user_id).unwrap().unwrap();
    let response = f.h.handle_agents_update_as(json!({"agent_id":name,"can_send_cross_agent":true}), Some(&caller)).await;
    assert!(matches!(response, crate::protocol::WsFrame::Response { ok: false, error: Some(ref error), .. }
        if error.to_string().contains("只能縮小")), "{response:?}");
    conn(&f).execute("DELETE FROM member_template_openings", []).unwrap();
    let response = f.h.handle_agents_update_as(json!({"agent_id":name,"monthly_limit_cents":100}), Some(&caller)).await;
    assert!(matches!(response, crate::protocol::WsFrame::Response { ok: false, error: Some(ref error), .. }
        if error.to_string().contains("無法確認")), "{response:?}");
}

fn avatar_template_settings(f: &Fixture, template: &company::CompanyTemplate) {
    // Selecting an avatar template is independent of enabling Google sign-in.
    std::fs::write(f.home.path().join("config.toml"), format!(
        "[member_self_create]\nenabled=true\nper_member_limit=1\nhourly_create_limit=20\n\
         [google_signin]\nenabled=false\navatar_template='company:{}'\navatar_template_revision={}\n",
        template.id, template.revision)).unwrap();
}

fn ordinary_template(f: &Fixture) -> company::CompanyTemplate {
    let template = company::create(f.home.path(), "一般助理", "測試", &f.template.agent_toml,
        "# Ordinary assistant", "", BTreeMap::new(), false, vec![]).unwrap();
    f.db.open_template("admin", &template.id, template.revision as i64, &[]).unwrap();
    template
}

fn ordinary_request(template: &company::CompanyTemplate) -> Value {
    json!({"template_id": format!("company:{}", template.id), "revision": template.revision,
        "display_name": "一般助理", "avatar_for_user": "another-member", "is_avatar": true})
}

#[tokio::test]
async fn avatar_template_no_seat() {
    let f = fixture().await;
    avatar_template_settings(&f, &f.template);
    // The company's only seat is already in use.
    std::fs::create_dir(f.home.path().join("agents/company-worker")).unwrap();
    std::fs::write(f.home.path().join("agents/company-worker/agent.toml"),
        "[agent]\nname='company-worker'\nstatus='active'\n").unwrap();
    f.h.set_agent_cap_fixture(Some(1)).await;
    let mut params = request(&f);
    params["avatar_for_user"] = json!("another-member");
    params["role"] = json!("main");
    params["reports_to"] = json!("company-worker");
    let result = f.h.create_member_employee(&params, &f.ctx).await.unwrap();
    let name = result["agent_name"].as_str().unwrap();
    assert_eq!(f.db.avatar_agent(&f.ctx.user_id).unwrap().as_deref(), Some(name));
    assert_eq!(f.db.configured_primary_agent(&f.ctx.user_id).unwrap().as_deref(), Some(name));
    assert_eq!(f.db.check_agent_access(&f.ctx.user_id, name).unwrap(), Some(duduclaw_auth::AccessLevel::Owner));
    assert_eq!(duduclaw_auth::db::personal_agent_owner(&conn(&f), name).unwrap().as_deref(), Some(f.ctx.user_id.as_str()));
    assert!(!f.db.is_self_created(name).unwrap());
    let seats = duduclaw_core::agent_seats::seat_holders(f.home.path()).unwrap();
    assert_eq!(seats.len(), 1);
    assert_eq!(seats[0].id, "company-worker");
    assert!(duduclaw_core::agent_seats::avatar_exemptions_in(&conn(&f)).unwrap().contains(name));
    let table: toml::Table = std::fs::read_to_string(f.home.path().join("agents").join(name)
        .join("agent.toml")).unwrap().parse().unwrap();
    assert_eq!(table["agent"]["role"].as_str(), Some("specialist"));
    assert_eq!(table["agent"]["reports_to"].as_str(), Some(""));
    assert_eq!(table["agent"]["department"].as_str(), Some(""));
    // Avatar permissions retain the selected avatar template's semantics.
    assert_eq!(table["permissions"]["can_send_cross_agent"].as_bool(), Some(true));
    let actor: String = conn(&f).query_row("SELECT user_id FROM auth_audit_log WHERE action='user.create_avatar'",
        [], |r| r.get(0)).unwrap();
    assert_eq!(actor, f.ctx.user_id);
}

#[tokio::test]
async fn second_avatar_refused() {
    let f = fixture().await;
    avatar_template_settings(&f, &f.template);
    let first = f.h.create_member_employee(&request(&f), &f.ctx).await.unwrap();
    assert_eq!(f.h.create_member_employee(&request(&f), &f.ctx).await,
        Err("self_create_avatar_exists".into()));
    assert_eq!(f.db.avatar_agent(&f.ctx.user_id).unwrap().as_deref(), first["agent_name"].as_str());
    assert_eq!(std::fs::read_dir(f.home.path().join("agents")).unwrap().count(), 1);
    assert_eq!(conn(&f).query_row("SELECT COUNT(*) FROM avatar_seat_grants", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
}

#[tokio::test]
async fn other_template_counts_seat() {
    let f = fixture().await;
    avatar_template_settings(&f, &f.template);
    let ordinary = ordinary_template(&f);
    let result = f.h.create_member_employee(&ordinary_request(&ordinary), &f.ctx).await.unwrap();
    let name = result["agent_name"].as_str().unwrap();
    assert_eq!(f.db.avatar_agent(&f.ctx.user_id).unwrap(), None);
    assert!(f.db.is_self_created(name).unwrap());
    let seats = duduclaw_core::agent_seats::seat_holders(f.home.path()).unwrap();
    assert_eq!(seats.len(), 1);
    assert_eq!(seats[0].id, name);
    assert!(duduclaw_core::agent_seats::avatar_exemptions_in(&conn(&f)).unwrap().is_empty());
    f.h.set_agent_cap_fixture(Some(1)).await;
    assert_eq!(f.h.create_member_employee(&ordinary_request(&ordinary), &f.ctx).await,
        Err("self_create_company_full".into()));
}

#[tokio::test]
async fn per_member_limit_excludes_avatar() {
    for avatar_first in [true, false] {
        let f = fixture().await;
        avatar_template_settings(&f, &f.template);
        let ordinary = ordinary_template(&f);
        let avatar = request(&f);
        let employee = ordinary_request(&ordinary);
        let requests = if avatar_first { [&avatar, &employee] } else { [&employee, &avatar] };
        for params in requests {
            f.h.create_member_employee(params, &f.ctx).await.unwrap();
        }
        assert_eq!(f.db.self_created_for(&f.ctx.user_id).unwrap().len(), 1);
        assert_eq!(duduclaw_core::agent_seats::seat_holders(f.home.path()).unwrap().len(), 1);
        assert_eq!(f.h.create_member_employee(&employee, &f.ctx).await,
            Err("self_create_member_limit".into()));
    }
}

#[tokio::test]
async fn avatar_template_parallel_requests_create_one_avatar() {
    let f = fixture().await;
    avatar_template_settings(&f, &f.template);
    let params = request(&f);
    let (a, b) = tokio::join!(f.h.create_member_employee(&params, &f.ctx),
        f.h.create_member_employee(&params, &f.ctx));
    assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1, "{a:?} {b:?}");
    assert!(a == Err("self_create_avatar_exists".into()) || b == Err("self_create_avatar_exists".into()));
    assert_eq!(std::fs::read_dir(f.home.path().join("agents")).unwrap().count(), 1);
    assert_eq!(conn(&f).query_row("SELECT COUNT(*) FROM avatar_seat_grants", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    assert!(f.db.self_created_for(&f.ctx.user_id).unwrap().is_empty());
}

#[tokio::test]
async fn avatar_template_unreadable_grants_roll_back() {
    let f = fixture().await;
    avatar_template_settings(&f, &f.template);
    conn(&f).execute_batch("ALTER TABLE avatar_seat_grants RENAME COLUMN nonce TO unreadable_nonce;").unwrap();
    assert_eq!(f.h.create_member_employee(&request(&f), &f.ctx).await, Err("self_create_retry".into()));
    assert_eq!(f.db.avatar_agent(&f.ctx.user_id).unwrap(), None);
    assert_eq!(f.db.configured_primary_agent(&f.ctx.user_id).unwrap(), None);
    assert_eq!(std::fs::read_dir(f.home.path().join("agents")).unwrap().count(), 0);
    assert_eq!(conn(&f).query_row("SELECT COUNT(*) FROM user_agent_bindings", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    assert_eq!(conn(&f).query_row("SELECT COUNT(*) FROM isolation_personal_agents", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    assert_eq!(conn(&f).query_row("SELECT COUNT(*) FROM auth_audit_log WHERE action='user.create_avatar'",
        [], |r| r.get::<_, i64>(0)).unwrap(), 0);
}

#[tokio::test]
async fn avatar_template_stale_revision_refused() {
    let f = fixture().await;
    let mut stale = f.template.clone();
    stale.revision += 1;
    avatar_template_settings(&f, &stale);
    assert_eq!(f.h.create_member_employee(&request(&f), &f.ctx).await,
        Err("self_create_template_changed".into()));
    assert_eq!(f.db.avatar_agent(&f.ctx.user_id).unwrap(), None);
    assert_eq!(std::fs::read_dir(f.home.path().join("agents")).unwrap().count(), 0);
}
