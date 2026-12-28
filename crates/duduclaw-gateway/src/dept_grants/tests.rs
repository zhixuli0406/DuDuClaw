use super::*;
use std::sync::Arc;

use duduclaw_auth::{JwtConfig, UserDb};
use duduclaw_core::EditionProfile;

/// Shared with later RPC matrix tests. Personal-only p1 needs an isolated
/// process: the production ACL restriction is a home-bound global OnceLock,
/// with no scoped test override. Do not install it in this parallel fixture.
pub(crate) struct Fixture {
    pub(crate) h: MethodHandler,
    pub(crate) db: Arc<UserDb>,
    pub(crate) home: PathBuf,
    pub(crate) admin: UserContext,
    pub(crate) mgr_a: UserContext,
    pub(crate) mgr_b: UserContext,
    pub(crate) emp: UserContext,
    _dir: crate::fs_safe::GatewayTestHome,
}

pub(crate) async fn fixture() -> Fixture {
    let dir = crate::fs_safe::gateway_test_home();
    let home = dir.path().canonicalize().unwrap();
    std::fs::write(home.join("config.toml"), "[general]\ndefault_agent = 'main'\n").unwrap();
    let mut org = String::from("schema = 1\n");
    for (id, department, role) in [
        ("a1", "sales", "specialist"), ("a2", "sales", "specialist"),
        ("b1", "mfg", "specialist"), ("main", "sales", "main"),
    ] {
        crate::trigger_route::tests::write_agent(&home.join("agents"), id, id, "", role, "");
        let path = home.join("agents").join(id).join("agent.toml");
        let raw = std::fs::read_to_string(&path).unwrap();
        std::fs::write(path, raw.replace("[agent]", &format!("[agent]\ndepartment = '{department}'"))).unwrap();
        org.push_str(&format!("\n[agents.{id}]\ndepartment = '{department}'\nreports_to = ''\n"));
    }
    std::fs::write(home.join("org.toml"), org).unwrap();
    let db = Arc::new(UserDb::new(&home.join("users.db")).unwrap());
    let add = |id: &str, role: UserRole| {
        let user = db.create_user(&format!("{id}@example.invalid"), id, "isolated-test-password", role).unwrap();
        rusqlite::Connection::open(home.join("users.db")).unwrap()
            .execute("UPDATE users SET id=?1 WHERE id=?2", rusqlite::params![id, user.id]).unwrap();
        let mut ctx = db.live_user_context(id).unwrap().unwrap();
        ctx.origin = ContextOrigin::DashboardSession;
        ctx
    };
    let admin = add("admin", UserRole::Admin);
    let mgr_a = add("mgrA", UserRole::Manager);
    let mgr_b = add("mgrB", UserRole::Manager);
    let emp = add("emp", UserRole::Employee);
    db.set_dept_grants(&admin.user_id, &mgr_a.user_id, "sales", &GrantGroup::ALL, true).unwrap();
    let h = MethodHandler::new(home.clone()).await;
    h.set_test_edition(Some(EditionProfile::Enterprise)).await;
    h.set_user_db(db.clone(), Arc::new(JwtConfig::new(b"test-secret-at-least-32-bytes-long!!"))).await;
    h.registry().write().await.scan().await.unwrap();
    Fixture { h, db, home, admin, mgr_a, mgr_b, emp, _dir: dir }
}

fn allows_create(view: &DeptGrantView, agent: &str) -> bool {
    department_grant_allows(view, agent, GrantGroup::Schedules, GrantAction::Create)
}

pub(crate) fn make_personal(f: &Fixture, agent: &str) -> UserContext {
    rusqlite::Connection::open(f.home.join("users.db")).unwrap().execute(
        "INSERT INTO isolation_personal_agents(agent_name, owner_user_id, created_at) VALUES (?1, ?2, 'now')",
        rusqlite::params![agent, f.mgr_a.user_id],
    ).unwrap();
    f.db.bind_agent(&f.mgr_a.user_id, agent, duduclaw_auth::AccessLevel::Owner).unwrap();
    crate::personal_visibility::invalidate_owner_cache(&f.home);
    let mut owner = f.db.live_user_context(&f.mgr_a.user_id).unwrap().unwrap();
    owner.origin = ContextOrigin::DashboardSession;
    owner
}

#[tokio::test]
async fn personal_owner_never_inherits_any_department_grant() {
    let f = fixture().await;
    let owner = make_personal(&f, "a1");
    let restriction = crate::personal_visibility::AclRestriction::with_flag(&f.home, true);
    assert!(owner.has_agent_access_under("a1", duduclaw_auth::AccessLevel::Owner, Some(&restriction)));
    let view = DeptGrantView::load(&f.h, &owner).await;
    assert_eq!(grant_target_department(&view, "a1"), Ok(None));
    for group in GrantGroup::ALL {
        for action in [GrantAction::Read, GrantAction::Create, GrantAction::Edit,
            GrantAction::Toggle, GrantAction::Remove, GrantAction::Restore,
            GrantAction::RunNow, GrantAction::RequestInstall, GrantAction::Decide] {
            assert!(!department_grant_allows(&view, "a1", group, action));
        }
        assert!(department_grant_allows(&view, "a2", group, GrantAction::Read));
    }
}

#[tokio::test]
async fn ownership_read_error_denies_all_department_grants() {
    let f = fixture().await;
    let view = DeptGrantView::load(&f.h, &f.mgr_a).await;
    assert!(allows_create(&view, "a1"));
    rusqlite::Connection::open(f.home.join("users.db")).unwrap()
        .execute_batch("DROP TABLE isolation_personal_agents").unwrap();
    crate::personal_visibility::invalidate_owner_cache(&f.home);
    assert_eq!(grant_target_department(&view, "a1"), Err(()));
    for group in GrantGroup::ALL {
        assert!(!department_grant_allows(&view, "a1", group, GrantAction::Read));
    }
    assert!(!DeptGrantView::notification_allows(&f.home, &f.mgr_a.user_id, "a1"));
}

#[tokio::test]
async fn grants_exclude_other_departments_and_main_agents() {
    let f = fixture().await;
    let view = DeptGrantView::load(&f.h, &f.mgr_a).await;
    assert!(!view.is_empty());
    assert!(allows_create(&view, "a1"));
    assert!(allows_create(&view, "a2"));
    for id in ["b1", "main", "../a1", "missing"] { assert!(!allows_create(&view, id), "{id}"); }
    assert_eq!(view.departments_for(GrantGroup::Schedules), vec!["sales".to_string()]);
    for ctx in [&f.admin, &f.mgr_b, &f.emp] {
        assert!(DeptGrantView::load(&f.h, ctx).await.is_empty());
    }
    assert!(!allows_create(&DeptGrantView::empty(), "a1"));
    assert!(DeptGrantView::empty().departments_for(GrantGroup::Cost).is_empty());
}

#[tokio::test]
async fn registry_missing_target_denied() {
    let f = fixture().await;
    // Create a valid target after the registry scan, with matching authority/mirror.
    crate::trigger_route::tests::write_agent(&f.home.join("agents"), "a3", "a3", "", "specialist", "");
    let path = f.home.join("agents/a3/agent.toml");
    let raw = std::fs::read_to_string(&path).unwrap();
    std::fs::write(path, raw.replace("[agent]", "[agent]\ndepartment = 'sales'")).unwrap();
    let org_path = f.home.join("org.toml");
    let org = std::fs::read_to_string(&org_path).unwrap();
    std::fs::write(org_path, format!("{org}\n[agents.a3]\ndepartment = 'sales'\nreports_to = ''\n")).unwrap();
    assert_eq!(duduclaw_agent::skill_loader::authoritative_department(&f.home, "a3"), Some("sales".into()));
    let view = DeptGrantView::load(&f.h, &f.mgr_a).await;
    assert!(allows_create(&view, "a1"));
    assert!(!allows_create(&view, "a3"));
}

#[tokio::test]
async fn role_changed_to_main_after_scan_denied() {
    let f = fixture().await;
    let view = DeptGrantView::load(&f.h, &f.mgr_a).await;
    assert!(allows_create(&view, "a2"));
    let path = f.home.join("agents/a2/agent.toml");
    let raw = std::fs::read_to_string(&path).unwrap();
    std::fs::write(path, raw.replace("role = \"specialist\"", "role = \"main\"")).unwrap();
    assert!(!allows_create(&view, "a2"));
    assert!(!allows_create(&DeptGrantView::load(&f.h, &f.mgr_a).await, "a2"));
}

#[tokio::test]
async fn unreadable_agent_toml_denied() {
    let f = fixture().await;
    let view = DeptGrantView::load(&f.h, &f.mgr_a).await;
    assert!(allows_create(&view, "a1"));
    std::fs::write(f.home.join("agents/a1/agent.toml"), "invalid TOML !").unwrap();
    assert!(!allows_create(&view, "a1"));
}

#[tokio::test]
async fn config_name_alias_not_accepted() {
    let f = fixture().await;
    let path = f.home.join("agents/a1/agent.toml");
    let raw = std::fs::read_to_string(&path).unwrap();
    let aliased = raw.replace("name = \"a1\"", "name = \"alias\"");
    std::fs::write(&path, &aliased).unwrap();
    f.h.registry().write().await.scan().await.unwrap();
    // Give the alias valid on-disk authority without adding its directory to
    // the registry, so rejection cannot depend on a missing file or mirror.
    std::fs::create_dir(f.home.join("agents/alias")).unwrap();
    std::fs::write(f.home.join("agents/alias/agent.toml"), aliased).unwrap();
    let org_path = f.home.join("org.toml");
    let org = std::fs::read_to_string(&org_path).unwrap();
    std::fs::write(org_path, format!("{org}\n[agents.alias]\ndepartment = 'sales'\nreports_to = ''\n")).unwrap();
    assert_eq!(duduclaw_agent::skill_loader::authoritative_department(&f.home, "alias"), Some("sales".into()));
    let view = DeptGrantView::load(&f.h, &f.mgr_a).await;
    assert_eq!(view.loaded_agents.get("a1").map(String::as_str), Some("alias"));
    assert!(allows_create(&view, "a1"));
    assert!(!allows_create(&view, "alias"));
}

#[tokio::test]
async fn actions_outside_constant_table_are_denied() {
    let f = fixture().await;
    let view = DeptGrantView::load(&f.h, &f.mgr_a).await;
    assert!(!department_grant_allows(&view, "a1", GrantGroup::Cost, GrantAction::Edit));
    assert!(!department_grant_allows(&view, "a1", GrantGroup::Skills, GrantAction::Create));
}

#[tokio::test]
async fn user_department_change_grants_nothing() {
    let f = fixture().await;
    rusqlite::Connection::open(f.home.join("users.db")).unwrap()
        .execute("UPDATE users SET department='sales' WHERE id=?1", [&f.mgr_b.user_id]).unwrap();
    let view = DeptGrantView::load(&f.h, &f.mgr_b).await;
    assert!(view.is_empty());
    assert!(!allows_create(&view, "a1"));
}

#[tokio::test]
async fn agent_department_mirror_mismatch_denies() {
    let f = fixture().await;
    let view = DeptGrantView::load(&f.h, &f.mgr_a).await;
    assert!(allows_create(&view, "a1"));
    let path = f.home.join("agents/a1/agent.toml");
    let raw = std::fs::read_to_string(&path).unwrap();
    std::fs::write(path, raw.replace("department = 'sales'", "department = 'mfg'")).unwrap();
    assert!(!allows_create(&view, "a1"));
}

#[tokio::test]
async fn revoked_grant_denies_next_rpc() {
    let f = fixture().await;
    assert!(allows_create(&DeptGrantView::load(&f.h, &f.mgr_a).await, "a1"));
    f.db.set_dept_grants(&f.admin.user_id, &f.mgr_a.user_id, "sales", &[], true).unwrap();
    assert!(!allows_create(&DeptGrantView::load(&f.h, &f.mgr_a).await, "a1"));
}

#[tokio::test]
async fn member_keys_chat_mcp_and_admin_tokens_have_no_grants() {
    let f = fixture().await;
    for origin in [ContextOrigin::MemberKey, ContextOrigin::Other, ContextOrigin::AdminToken] {
        let mut ctx = f.mgr_a.clone();
        ctx.origin = origin;
        assert!(DeptGrantView::load(&f.h, &ctx).await.is_empty(), "{origin:?}");
    }
    let mut ctx = f.mgr_a.clone();
    ctx.member_key_id = Some("key-id".into());
    assert!(DeptGrantView::load(&f.h, &ctx).await.is_empty());
    ctx.member_key_id = None;
    ctx.user_id = "system".into();
    assert!(DeptGrantView::load(&f.h, &ctx).await.is_empty());
}

#[tokio::test]
async fn personal_edition_view_is_empty() {
    let f = fixture().await;
    assert!(!DeptGrantView::load(&f.h, &f.mgr_a).await.is_empty());
    f.h.set_edition_override(Some(EditionProfile::Personal)).await;
    assert!(DeptGrantView::load(&f.h, &f.mgr_a).await.is_empty());
}

#[tokio::test]
async fn unreadable_org_toml_denies() {
    let f = fixture().await;
    let view = DeptGrantView::load(&f.h, &f.mgr_a).await;
    assert!(allows_create(&view, "a1"));
    std::fs::write(f.home.join("org.toml"), "invalid TOML !").unwrap();
    assert!(!allows_create(&view, "a1"));
    std::fs::remove_file(f.home.join("org.toml")).unwrap();
    assert!(!allows_create(&DeptGrantView::load(&f.h, &f.mgr_a).await, "a1"));
}

#[tokio::test]
async fn manager_demoted_to_employee_has_empty_view() {
    let f = fixture().await;
    rusqlite::Connection::open(f.home.join("users.db")).unwrap()
        .execute("UPDATE users SET role='employee' WHERE id=?1", [&f.mgr_a.user_id]).unwrap();
    assert!(DeptGrantView::load(&f.h, &f.mgr_a).await.is_empty());
}

#[tokio::test]
async fn suspended_manager_has_empty_view() {
    let f = fixture().await;
    rusqlite::Connection::open(f.home.join("users.db")).unwrap()
        .execute("UPDATE users SET status='suspended' WHERE id=?1", [&f.mgr_a.user_id]).unwrap();
    assert!(DeptGrantView::load(&f.h, &f.mgr_a).await.is_empty());
}

#[tokio::test]
async fn must_change_password_has_empty_view() {
    let f = fixture().await;
    rusqlite::Connection::open(f.home.join("users.db")).unwrap()
        .execute("UPDATE users SET must_change_password=1 WHERE id=?1", [&f.mgr_a.user_id]).unwrap();
    assert!(DeptGrantView::load(&f.h, &f.mgr_a).await.is_empty());
}

#[tokio::test]
async fn credential_epoch_change_denies_stale_session() {
    let f = fixture().await;
    rusqlite::Connection::open(f.home.join("users.db")).unwrap()
        .execute("UPDATE users SET credential_epoch=credential_epoch+1 WHERE id=?1", [&f.mgr_a.user_id]).unwrap();
    assert!(DeptGrantView::load(&f.h, &f.mgr_a).await.is_empty());
}

#[tokio::test]
async fn department_names_match_exact_case() {
    let f = fixture().await;
    f.db.set_dept_grants(&f.admin.user_id, &f.mgr_a.user_id, "sales", &[], true).unwrap();
    f.db.set_dept_grants(&f.admin.user_id, &f.mgr_a.user_id, "Sales", &GrantGroup::ALL, true).unwrap();
    let view = DeptGrantView::load(&f.h, &f.mgr_a).await;
    assert_eq!(view.departments_for(GrantGroup::Schedules), vec!["Sales".to_string()]);
    assert!(!allows_create(&view, "a1"));
}

#[tokio::test]
async fn unavailable_account_or_grant_store_denies() {
    let f = fixture().await;
    let mut missing = f.mgr_a.clone();
    missing.user_id = "missing".into();
    assert!(DeptGrantView::load(&f.h, &missing).await.is_empty());
    rusqlite::Connection::open(f.home.join("users.db")).unwrap()
        .execute("DROP TABLE department_manager_grants", []).unwrap();
    assert!(DeptGrantView::load(&f.h, &f.mgr_a).await.is_empty());
}

#[tokio::test]
async fn default_directory_alias_and_main_role_are_excluded() {
    let f = fixture().await;
    // The default is a directory id; its config name differs. Both are excluded.
    let path = f.home.join("agents/a1/agent.toml");
    let raw = std::fs::read_to_string(&path).unwrap();
    std::fs::write(path, raw.replace("name = \"a1\"", "name = \"alias\"")).unwrap();
    std::fs::write(f.home.join("config.toml"), "[general]\ndefault_agent = 'a1'\n").unwrap();
    f.h.registry().write().await.scan().await.unwrap();
    let view = DeptGrantView::load(&f.h, &f.mgr_a).await;
    assert!(view.main_agents.contains("alias"));
    for id in ["a1", "alias", "main"] { assert!(!allows_create(&view, id), "{id}"); }
    std::fs::write(f.home.join("config.toml"), "invalid TOML !").unwrap();
    assert!(DeptGrantView::load(&f.h, &f.mgr_a).await.is_empty());
}

#[tokio::test]
async fn user_principal_cannot_use_system_machine_shortcut() {
    let f = fixture().await;
    let view = DeptGrantView::load(&f.h, &f.mgr_a).await;
    let principal = format!("user:{}", f.mgr_a.user_id);
    assert_eq!(crate::on_behalf_of::PrincipalState::from_wire(Some(&principal)),
        crate::on_behalf_of::PrincipalState::Human(duduclaw_core::HumanPrincipal::User(f.mgr_a.user_id.clone())));
    assert!(!crate::on_behalf_of::access::system_operation_permitted(&f.home, Some(&principal)));
    assert!(allows_create(&view, "a1"));
    std::fs::write(duduclaw_core::preset::bindings_path(&f.home),
        "schema = 1\n[agents.a1]\npreset_id = 'system-operator'\n").unwrap();
    assert!(!allows_create(&view, "a1"));
}

#[tokio::test]
async fn grant_use_audits_mutations_but_not_reads() {
    let f = fixture().await;
    record_grant_use(&f.h, &f.mgr_a, "a1", GrantGroup::Skills, GrantAction::Read, "skills.list").await;
    record_grant_use(&f.h, &f.mgr_a, "a1", GrantGroup::Skills, GrantAction::Toggle, "skills.set_enabled").await;
    let conn = rusqlite::Connection::open(f.home.join("users.db")).unwrap();
    let count: i64 = conn.query_row("SELECT count(*) FROM auth_audit_log WHERE action='dept_grant_used'", [], |r| r.get(0)).unwrap();
    assert_eq!(count, 1);
    let (actor, target, detail): (String, String, String) = conn.query_row(
        "SELECT user_id, target, detail FROM auth_audit_log WHERE action='dept_grant_used'", [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    ).unwrap();
    assert_eq!(actor, f.mgr_a.user_id);
    assert_eq!(target, "a1");
    assert_eq!(serde_json::from_str::<serde_json::Value>(&detail).unwrap(),
        serde_json::json!({"group":"skills", "action":"toggle", "method":"skills.set_enabled"}));
}

#[test]
fn action_allowed_full_table() {
    use GrantAction::*;
    let actions = [Read, Create, Edit, Toggle, Remove, Restore, RunNow, RequestInstall, Decide];
    let expected = [
        (GrantGroup::Schedules,  [true, true, true, true, true, false, true, false, false]),
        (GrantGroup::Automation, [true, true, true, true, true, false, false, false, false]),
        (GrantGroup::Skills,     [true, false, false, true, true, true, false, true, false]),
        (GrantGroup::SkillsInstall, [true, true, false, false, false, false, false, false, true]),
        (GrantGroup::Cost,       [true, false, false, false, false, false, false, false, false]),
        (GrantGroup::EgressReview, [true, false, false, false, false, false, false, false, true]),
    ];
    for (group, row) in expected {
        for (action, allowed) in actions.into_iter().zip(row) {
            assert_eq!(action_allowed(group, action), allowed, "{group:?} {action:?}");
        }
    }
    for (action, name) in actions.into_iter().zip([
        "read", "create", "edit", "toggle", "remove", "restore", "run_now", "request_install", "decide",
    ]) { assert_eq!(action.as_str(), name); }
}

#[tokio::test]
async fn display_creator_access_lost_checks_accounts_bindings_and_exact_grant_targets() {
    let f = fixture().await;
    let mut display = DisplayCreatorAccessCache::load(&f.h).await;
    assert_eq!(display.display_creator_access_lost(None, "a1"), Some(false));
    assert_eq!(display.display_creator_access_lost(Some("missing"), "a1"), Some(true));
    assert_eq!(display.display_creator_access_lost(Some("admin"), "a1"), Some(false));
    assert_eq!(display.display_creator_access_lost(Some("mgrA"), "a1"), Some(false));
    for agent in ["b1", "main", "../a1", "A1", "missing"] {
        assert_eq!(display.display_creator_access_lost(Some("mgrA"), agent), Some(true), "{agent}");
    }
    // A cache is request-local; the next request reads fresh account/binding facts.
    let conn = rusqlite::Connection::open(f.home.join("users.db")).unwrap();
    conn.execute("INSERT INTO user_agent_bindings(user_id, agent_name, access_level, bound_at) VALUES ('emp','a1','operator','2026-11-27T00:00:00Z')", []).unwrap();
    let mut display = DisplayCreatorAccessCache::load(&f.h).await;
    assert_eq!(display.display_creator_access_lost(Some("emp"), "a1"), Some(false));
    assert_eq!(display.display_creator_access_lost(Some("emp"), "a2"), Some(true));
    conn.execute("UPDATE users SET status='suspended' WHERE id='emp'", []).unwrap();
    let mut display = DisplayCreatorAccessCache::load(&f.h).await;
    assert_eq!(display.display_creator_access_lost(Some("emp"), "a1"), Some(true));
    assert_eq!(display.creators.len(), 1);
}

#[tokio::test]
async fn display_creator_access_lost_preserves_unknown_reads_and_mirror_drift() {
    let f = fixture().await;
    let path = f.home.join("agents/a1/agent.toml");
    let raw = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, raw.replace("department = 'sales'", "department = 'mfg'")).unwrap();
    let mut display = DisplayCreatorAccessCache::load(&f.h).await;
    assert_eq!(display.display_creator_access_lost(Some("mgrA"), "a1"), Some(true));
    std::fs::write(&path, &raw).unwrap();
    std::fs::write(f.home.join("org.toml"), "invalid TOML !").unwrap();
    let mut display = DisplayCreatorAccessCache::load(&f.h).await;
    assert_eq!(display.display_creator_access_lost(Some("mgrA"), "a1"), None);
    assert_eq!(display.display_creator_access_lost(Some("admin"), "a1"), Some(false));
    rusqlite::Connection::open(f.home.join("users.db")).unwrap()
        .execute("DROP TABLE department_manager_grants", []).unwrap();
    let mut display = DisplayCreatorAccessCache::load(&f.h).await;
    assert_eq!(display.display_creator_access_lost(Some("mgrA"), "a1"), None);
    assert_eq!(display.display_creator_access_lost(None, "a1"), Some(false));
}

#[tokio::test]
async fn display_autopilot_creator_access_checks_exact_automation_grants_and_accounts() {
    let f = fixture().await;
    let mut display = DisplayAutopilotCreatorAccessCache::load(&f.h).await;
    assert_eq!(display.display_creator_access_lost(None, None), Some(false));
    assert_eq!(display.display_creator_access_lost(Some("missing"), Some("sales")), Some(true));
    for department in [None, Some("sales"), Some("mfg")] {
        assert_eq!(display.display_creator_access_lost(Some("admin"), department), Some(false));
    }
    assert_eq!(display.display_creator_access_lost(Some("mgrA"), Some("sales")), Some(false));
    for department in [None, Some("mfg"), Some("Sales"), Some("sale"), Some("sales-extra")] {
        assert_eq!(display.display_creator_access_lost(Some("mgrA"), department), Some(true));
    }
    for user in ["mgrB", "emp", ""] {
        assert_eq!(display.display_creator_access_lost(Some(user), Some("sales")), Some(true));
    }
    // A direct binding never substitutes for Automation authority.
    f.db.bind_agent("mgrA", "a2", duduclaw_auth::AccessLevel::Owner).unwrap();
    f.db.set_dept_grants("admin", "mgrA", "sales", &[GrantGroup::Schedules], true).unwrap();
    assert_eq!(display.display_creator_access_lost(Some("mgrA"), Some("sales")), Some(false));
    let mut fresh = DisplayAutopilotCreatorAccessCache::load(&f.h).await;
    assert_eq!(fresh.display_creator_access_lost(Some("mgrA"), Some("sales")), Some(true));
    assert_eq!(fresh.creators.len(), 1);
    f.db.set_dept_grants("admin", "mgrA", "sales", &[GrantGroup::Automation], true).unwrap();
    f.h.set_test_edition(Some(EditionProfile::Personal)).await;
    let mut personal = DisplayAutopilotCreatorAccessCache::load(&f.h).await;
    assert_eq!(personal.display_creator_access_lost(Some("mgrA"), Some("sales")), Some(true));
    assert_eq!(personal.display_creator_access_lost(Some("admin"), Some("sales")), Some(false));
    f.db.set_user_status("admin", UserStatus::Suspended).unwrap();
    f.db.set_user_status("mgrA", UserStatus::Suspended).unwrap();
    let mut suspended = DisplayAutopilotCreatorAccessCache::load(&f.h).await;
    for user in ["admin", "mgrA"] {
        assert_eq!(suspended.display_creator_access_lost(Some(user), Some("sales")), Some(true));
    }
}

#[tokio::test]
async fn display_autopilot_creator_access_preserves_unknown_and_legacy() {
    let f = fixture().await;
    rusqlite::Connection::open(f.home.join("users.db")).unwrap()
        .execute_batch("DROP TABLE department_manager_grants").unwrap();
    let mut display = DisplayAutopilotCreatorAccessCache::load(&f.h).await;
    assert_eq!(display.display_creator_access_lost(Some("mgrA"), Some("sales")), None);
    assert_eq!(display.display_creator_access_lost(None, Some("sales")), Some(false));
    assert_eq!(display.display_creator_access_lost(Some("admin"), None), Some(false));
    display.db = None;
    assert_eq!(display.display_creator_access_lost(Some("admin"), None), None);
    assert_eq!(display.display_creator_access_lost(None, None), Some(false));
}

#[tokio::test]
async fn skills_install_not_implied_by_skills() {
    let f = fixture().await;
    f.db.set_dept_grants(&f.admin.user_id, &f.mgr_a.user_id, "sales", &[GrantGroup::Skills], true).unwrap();
    let view = DeptGrantView::load(&f.h, &f.mgr_a).await;
    assert!(!department_grant_allows(&view, "a1", GrantGroup::SkillsInstall, GrantAction::Create));
    f.db.set_dept_grants(&f.admin.user_id, &f.mgr_a.user_id, "sales", &[GrantGroup::SkillsInstall], true).unwrap();
    let view = DeptGrantView::load(&f.h, &f.mgr_a).await;
    assert!(department_grant_allows(&view, "a1", GrantGroup::SkillsInstall, GrantAction::Create));
    for target in ["b1", "main", "global", "department:sales", "missing"] {
        assert!(!department_grant_allows(&view, target, GrantGroup::SkillsInstall, GrantAction::Create));
    }
}

#[derive(Clone)]
struct WarnCapture(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for WarnCapture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

async fn capture_warn_events<F, T>(fut: F) -> (T, String, Vec<serde_json::Value>)
where
    F: std::future::Future<Output = T>,
{
    use tracing::instrument::WithSubscriber;
    let buf = Arc::new(std::sync::Mutex::new(Vec::new()));
    let writer = WarnCapture(buf.clone());
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::WARN)
        .with_writer(move || writer.clone())
        .finish();
    let result = fut.with_subscriber(subscriber).await;
    let raw = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
    let events = raw
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect();
    (result, raw, events)
}

fn add_unique_user(f: &Fixture, email: &str, display_name: &str, role: UserRole) -> UserContext {
    let user = f
        .db
        .create_user(email, display_name, "isolated-test-password", role)
        .unwrap();
    let mut ctx = f.db.live_user_context(&user.id).unwrap().unwrap();
    ctx.origin = ContextOrigin::DashboardSession;
    ctx
}

#[tokio::test]
async fn non_managers_without_grants_and_non_session_callers_do_not_warn() {
    let f = fixture().await;
    let admin = add_unique_user(&f, "quiet-admin@example.invalid", "Quiet Admin", UserRole::Admin);
    let bootstrap_admin = add_unique_user(
        &f,
        "bootstrap-admin@example.invalid",
        "Bootstrap Admin",
        UserRole::Admin,
    );
    let employee = add_unique_user(
        &f,
        "quiet-employee@example.invalid",
        "Quiet Employee",
        UserRole::Employee,
    );
    let suspended_employee = add_unique_user(
        &f,
        "suspended-employee@example.invalid",
        "Suspended Employee",
        UserRole::Employee,
    );
    let conn = rusqlite::Connection::open(f.home.join("users.db")).unwrap();
    conn.execute(
        "UPDATE users SET must_change_password=1 WHERE id=?1",
        [&bootstrap_admin.user_id],
    )
    .unwrap();
    conn.execute(
        "UPDATE users SET status='suspended' WHERE id=?1",
        [&suspended_employee.user_id],
    )
    .unwrap();

    for ctx in [&admin, &bootstrap_admin, &employee, &suspended_employee, &f.mgr_b] {
        let (view, raw, events) = capture_warn_events(DeptGrantView::load(&f.h, ctx)).await;
        assert!(view.is_empty());
        assert!(events.is_empty(), "unexpected warn for {}: {raw}", ctx.user_id);
    }

    for origin in [ContextOrigin::AdminToken, ContextOrigin::MemberKey, ContextOrigin::Other] {
        let mut ctx = f.mgr_a.clone();
        ctx.origin = origin;
        let (view, raw, events) = capture_warn_events(DeptGrantView::load(&f.h, &ctx)).await;
        assert!(view.is_empty());
        assert!(events.is_empty(), "unexpected warn for {origin:?}: {raw}");
    }

    let mut key_ctx = f.mgr_a.clone();
    key_ctx.member_key_id = Some("mk-1".into());
    let (view, raw, events) = capture_warn_events(DeptGrantView::load(&f.h, &key_ctx)).await;
    assert!(view.is_empty());
    assert!(events.is_empty(), "unexpected warn for member_key_id: {raw}");

    let mut sys_ctx = f.mgr_a.clone();
    sys_ctx.user_id = "system".into();
    let (view, raw, events) = capture_warn_events(DeptGrantView::load(&f.h, &sys_ctx)).await;
    assert!(view.is_empty());
    assert!(events.is_empty(), "unexpected warn for system user: {raw}");

    f.h.set_edition_override(Some(EditionProfile::Personal)).await;
    let (view, raw, events) = capture_warn_events(DeptGrantView::load(&f.h, &f.mgr_a)).await;
    assert!(view.is_empty());
    assert!(events.is_empty(), "unexpected warn for personal edition: {raw}");
}

#[tokio::test]
async fn ineligible_managers_deny_and_warn_with_precise_reasons_and_no_pii() {
    let f = fixture().await;
    let suspended_email = "suspended-secret@corp.invalid";
    let suspended_name = "Suspended Alice";
    let suspended_mgr = add_unique_user(&f, suspended_email, suspended_name, UserRole::Manager);
    f.db.set_dept_grants(&f.admin.user_id, &suspended_mgr.user_id, "sales", &GrantGroup::ALL, true)
        .unwrap();

    let pw_email = "pw-secret@corp.invalid";
    let pw_name = "Password Bob";
    let pw_mgr = add_unique_user(&f, pw_email, pw_name, UserRole::Manager);
    f.db.set_dept_grants(
        &f.admin.user_id,
        &pw_mgr.user_id,
        "sales",
        &[GrantGroup::Schedules, GrantGroup::Skills],
        true,
    )
    .unwrap();

    let epoch_email = "epoch-secret@corp.invalid";
    let epoch_name = "Epoch Carol";
    let epoch_mgr = add_unique_user(&f, epoch_email, epoch_name, UserRole::Manager);
    f.db.set_dept_grants(
        &f.admin.user_id,
        &epoch_mgr.user_id,
        "sales",
        &[GrantGroup::Cost],
        true,
    )
    .unwrap();

    let conn = rusqlite::Connection::open(f.home.join("users.db")).unwrap();
    // Status update fires the cleanup trigger, leaving grant_count = 0 while
    // role remains Manager; denial must still warn as account_inactive.
    conn.execute(
        "UPDATE users SET status='suspended' WHERE id=?1",
        [&suspended_mgr.user_id],
    )
    .unwrap();
    conn.execute(
        "UPDATE users SET must_change_password=1 WHERE id=?1",
        [&pw_mgr.user_id],
    )
    .unwrap();
    conn.execute(
        "UPDATE users SET credential_epoch=credential_epoch+1 WHERE id=?1",
        [&epoch_mgr.user_id],
    )
    .unwrap();

    let cases = [
        (&suspended_mgr, suspended_email, suspended_name, "account_inactive", 0u64),
        (&pw_mgr, pw_email, pw_name, "must_change_password", 2u64),
        (&epoch_mgr, epoch_email, epoch_name, "credential_epoch_mismatch", 1u64),
    ];
    for (ctx, email, display_name, expected_reason, expected_grants) in cases {
        let (view, raw, events) = capture_warn_events(DeptGrantView::load(&f.h, ctx)).await;
        assert!(view.is_empty());
        assert!(!allows_create(&view, "a1"));
        assert_eq!(events.len(), 1, "{expected_reason}: {raw}");
        let fields = &events[0]["fields"];
        assert_eq!(fields["message"], "department grant view denied");
        assert_eq!(fields["reason"], expected_reason);
        assert_eq!(fields["grant_count"], expected_grants);
        assert_eq!(fields["suppressed"], 0);
        assert_eq!(fields["user_ref"], deidentified_user_ref(&ctx.user_id));
        assert!(!raw.contains(email), "email must not appear in warn log");
        assert!(!raw.contains(display_name), "display name must not appear in warn log");
        assert!(!raw.contains(&ctx.user_id), "full user id must not appear in warn log");
    }

    // Immediate repeat for the same (user_id, reason) stays denied but is throttled.
    let (view, raw, events) = capture_warn_events(DeptGrantView::load(&f.h, &pw_mgr)).await;
    assert!(view.is_empty());
    assert!(events.is_empty(), "second warn within window must be suppressed: {raw}");
}

#[tokio::test]
async fn non_manager_with_residual_grants_denies_and_warns() {
    let f = fixture().await;
    let emp_email = "demoted-secret@corp.invalid";
    let emp_name = "Demoted Dave";
    let emp = add_unique_user(&f, emp_email, emp_name, UserRole::Employee);

    let admin_email = "residual-admin@corp.invalid";
    let admin_name = "Residual Eve";
    let admin = add_unique_user(&f, admin_email, admin_name, UserRole::Admin);

    let conn = rusqlite::Connection::open(f.home.join("users.db")).unwrap();
    conn.execute(
        "INSERT INTO department_manager_grants(user_id, department, grp, granted_by, granted_at) \
         VALUES (?1, 'sales', 'schedules', 'admin', '2026-12-26T00:00:00Z')",
        [&emp.user_id],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO department_manager_grants(user_id, department, grp, granted_by, granted_at) \
         VALUES (?1, 'sales', 'skills', 'admin', '2026-12-26T00:00:00Z')",
        [&emp.user_id],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO department_manager_grants(user_id, department, grp, granted_by, granted_at) \
         VALUES (?1, 'sales', 'cost', 'admin', '2026-12-26T00:00:00Z')",
        [&admin.user_id],
    )
    .unwrap();

    for (ctx, email, display_name, expected_grants) in [
        (&emp, emp_email, emp_name, 2u64),
        (&admin, admin_email, admin_name, 1u64),
    ] {
        let (view, raw, events) = capture_warn_events(DeptGrantView::load(&f.h, ctx)).await;
        assert!(view.is_empty());
        assert!(!allows_create(&view, "a1"));
        assert_eq!(events.len(), 1, "residual grants must warn: {raw}");
        let fields = &events[0]["fields"];
        assert_eq!(fields["message"], "department grant view denied");
        assert_eq!(fields["reason"], "non_manager_with_residual_grants");
        assert_eq!(fields["grant_count"], expected_grants);
        assert_eq!(fields["suppressed"], 0);
        assert_eq!(fields["user_ref"], deidentified_user_ref(&ctx.user_id));
        assert!(!raw.contains(email), "email must not appear in warn log");
        assert!(!raw.contains(display_name), "display name must not appear in warn log");
        assert!(!raw.contains(&ctx.user_id), "full user id must not appear in warn log");
    }
}

#[test]
fn warn_throttle_enforces_window_suppression_counts_and_bounded_capacity() {
    let window = Duration::from_secs(300);
    let mut throttle = WarnThrottle::new(window, 2);
    let t0 = Instant::now();

    assert_eq!(throttle.record("user-1", "account_inactive", t0), Some(0));
    assert_eq!(
        throttle.record("user-1", "account_inactive", t0 + Duration::from_secs(60)),
        None
    );
    assert_eq!(
        throttle.record("user-1", "account_inactive", t0 + Duration::from_secs(120)),
        None
    );
    assert_eq!(
        throttle.record("user-1", "account_inactive", t0 + Duration::from_secs(299)),
        None
    );
    // Distinct reason for the same user has an independent bucket.
    assert_eq!(
        throttle.record("user-1", "must_change_password", t0 + Duration::from_secs(10)),
        Some(0)
    );
    assert_eq!(throttle.len(), 2);

    // At window expiry, the suppressed count is reported and reset.
    assert_eq!(
        throttle.record("user-1", "account_inactive", t0 + Duration::from_secs(300)),
        Some(3)
    );
    assert_eq!(
        throttle.record("user-1", "account_inactive", t0 + Duration::from_secs(360)),
        None
    );
    assert_eq!(
        throttle.record("user-1", "account_inactive", t0 + Duration::from_secs(600)),
        Some(1)
    );

    // Bounded capacity: inserting when full sweeps expired entries first, or
    // evicts the oldest active entry so size never exceeds max_entries.
    let mut bounded = WarnThrottle::new(window, 2);
    assert_eq!(bounded.record("u1", "account_inactive", t0), Some(0));
    assert_eq!(
        bounded.record("u2", "account_inactive", t0 + Duration::from_secs(10)),
        Some(0)
    );
    assert_eq!(bounded.len(), 2);

    // Both u1 and u2 are still active; inserting u3 evicts oldest (u1).
    assert_eq!(
        bounded.record("u3", "account_inactive", t0 + Duration::from_secs(20)),
        Some(0)
    );
    assert_eq!(bounded.len(), 2);
    assert_eq!(
        bounded.record("u2", "account_inactive", t0 + Duration::from_secs(30)),
        None
    );
    assert_eq!(
        bounded.record("u3", "account_inactive", t0 + Duration::from_secs(30)),
        None
    );

    // After u2 and u3 expire, inserting u4 sweeps both expired entries.
    assert_eq!(
        bounded.record("u4", "account_inactive", t0 + Duration::from_secs(320)),
        Some(0)
    );
    assert_eq!(bounded.len(), 1);

    // Zero capacity never panics and does not store entries.
    let mut disabled = WarnThrottle::new(window, 0);
    assert_eq!(disabled.record("u1", "account_inactive", t0), Some(0));
    assert_eq!(disabled.len(), 0);
}

#[test]
fn deidentified_user_ref_is_utf8_safe_and_strips_controls() {
    assert_eq!(
        deidentified_user_ref("550e8400-e29b-41d4-a716-446655440000"),
        "550e8400"
    );
    assert_eq!(deidentified_user_ref("mgrA"), "mgrA");
    assert_eq!(deidentified_user_ref(""), "<empty>");
    assert_eq!(deidentified_user_ref("\n\r\t\u{202E}"), "<empty>");
    assert_eq!(deidentified_user_ref("ab\ncd\r\tefghij"), "abcdefgh");
    // Multi-byte UTF-8 input is truncated by codepoint count without panicking.
    let multibyte = "\u{6e2c}\u{8a66}".repeat(6);
    let shortened = deidentified_user_ref(&multibyte);
    assert_eq!(shortened.chars().count(), USER_REF_MAX_CHARS);
}
