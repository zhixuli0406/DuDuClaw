//! RM-215 combined chart. Only explicitly projected organization metadata leaves here.
use super::*;
use super::org_chart_settings_rpc::{org_chart_scope, Scope};
use duduclaw_auth::org_chart::{self, ChartPerson, ChartPersonStub};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

struct ChartSnapshot {
    ctx: UserContext,
    scope: Scope,
    scope_valid: bool,
    department: Option<String>,
    people: Vec<ChartPerson>,
    people_stubs: Vec<ChartPersonStub>,
    personal: BTreeMap<String, String>,
    avatars: BTreeMap<String, String>,
    self_created: BTreeMap<String, String>,
    responsible: BTreeMap<String, BTreeSet<String>>,
}

/// Role, department, bindings and projection inputs share one read transaction.
/// Authentication provenance is retained, but never changes chart visibility.
fn chart_snapshot(home: &Path, ctx: &UserContext) -> Result<ChartSnapshot, String> {
    use crate::fs_safe::sqlite::{open_existing, Access};
    let mut conn = open_existing(home, "users.db", Access::ReadOnly)?;
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    let mut people = org_chart::chart_people(&tx)?;
    let caller = people.iter().find(|p| p.id == ctx.user_id).ok_or(PERMISSION_DENIED)?;
    let (must_change, epoch): (bool, u64) = tx.query_row(
        "SELECT must_change_password, credential_epoch FROM users WHERE id=?1",
        [&ctx.user_id], |row| Ok((row.get(0)?, row.get(1)?)),
    ).map_err(|e| e.to_string())?;
    if caller.status != duduclaw_auth::UserStatus::Active || must_change || epoch != ctx.credential_epoch {
        return Err(PERMISSION_DENIED.into());
    }
    let mut live = ctx.clone();
    live.role = caller.role;
    live.agent_access.clear();
    live.team_access.clear();
    let department = caller.department.clone().filter(|d| !d.is_empty());
    let (scope, scope_valid) = org_chart_scope(home);
    let scope = if scope == Scope::Department && department.is_none() { Scope::Own } else { scope };
    let mut visible: BTreeSet<String> = people.iter().filter(|p| live.is_admin()
        || p.id == live.user_id || scope == Scope::Company
        || (scope == Scope::Department && p.department.as_ref() == department.as_ref()))
        .map(|p| p.id.clone()).collect();
    if live.role == UserRole::Manager {
        // Same bounded tree as users.my_team: offboarded people are absent,
        // suspended managers relay reports, stray Employee parents do not.
        let mut frontier = BTreeSet::from([live.user_id.clone()]);
        let mut visited = frontier.clone();
        for _ in 0..duduclaw_auth::org::MAX_ORG_DEPTH {
            let children: Vec<_> = people.iter().filter(|p| !visited.contains(&p.id)
                && p.manager_id.as_ref().is_some_and(|id| frontier.contains(id))).collect();
            frontier.clear();
            for child in children {
                visible.insert(child.id.clone());
                visited.insert(child.id.clone());
                if child.role.at_least(UserRole::Manager) { frontier.insert(child.id.clone()); }
            }
            if frontier.is_empty() { break; }
        }
    }
    people.retain(|p| visible.contains(&p.id));
    let ids: Vec<_> = visible.iter().cloned().collect();
    let people_stubs = org_chart::people_chain_stubs(&tx, &ids,
        if scope == Scope::Own { 1 } else { duduclaw_auth::org::MAX_ORG_DEPTH })?;
    let shown: BTreeSet<_> = ids.iter().chain(people_stubs.iter().map(|p| &p.id)).collect();
    for person in &mut people {
        person.is_self = person.id == live.user_id;
        if person.manager_id.as_ref().is_some_and(|id| !shown.contains(id)) {
            person.manager_id = None;
        }
    }
    let personal = org_chart::personal_owner_map(&tx)?;
    let avatars = org_chart::current_avatar_map(&tx)?;
    let created = org_chart::self_created_set(&tx)?;
    let mut self_created = BTreeMap::new();
    for name in created {
        let owner: String = tx.query_row(
            "SELECT owner_user_id FROM member_self_created_agents WHERE agent_name=?1 AND deleted_at IS NULL",
            [&name], |row| row.get(0),
        ).map_err(|e| e.to_string())?;
        self_created.insert(name, owner);
    }
    let mut responsible: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    {
        let mut stmt = tx.prepare("SELECT user_id, agent_name, access_level FROM user_agent_bindings")
            .map_err(|e| e.to_string())?;
        let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?,
            row.get::<_, String>(1)?, row.get::<_, String>(2)?))).map_err(|e| e.to_string())?;
        for row in rows {
            let (user, agent, level) = row.map_err(|e| e.to_string())?;
            let level: AccessLevel = level.parse()?;
            if user == live.user_id { live.agent_access.insert(agent.clone(), level); }
            if level == AccessLevel::Owner && visible.contains(&user) {
                responsible.entry(agent).or_default().insert(user);
            }
        }
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(ChartSnapshot { ctx: live, scope, scope_valid, department, people, people_stubs,
        personal, avatars, self_created, responsible })
}

/// Only the count is added to users.me; no other person's data is returned.
pub(super) fn org_people_count(home: &Path) -> Result<usize, String> {
    let conn = crate::fs_safe::sqlite::open_existing(home, "users.db",
        crate::fs_safe::sqlite::Access::ReadOnly)?;
    org_chart::chart_people(&conn).map(|people| people.len())
}

impl MethodHandler {
    pub(crate) async fn handle_org_chart(&self, ctx: &UserContext) -> WsFrame {
        if self.resolve_edition_profile().await.is_personal() {
            return super::gates::enterprise_only_reject_frame();
        }
        if self.user_db.read().await.is_none() {
            return WsFrame::error_response("", PERMISSION_DENIED);
        }
        let (home, caller) = (self.home_dir.clone(), ctx.clone());
        let snapshot = match tokio::task::spawn_blocking(move || chart_snapshot(&home, &caller)).await {
            Ok(Ok(snapshot)) => snapshot,
            _ => return WsFrame::error_response("", PERMISSION_DENIED),
        };
        let hidden = match self.personal_hidden_agents(&snapshot.ctx).await {
            Ok(hidden) => hidden,
            Err(_) => return WsFrame::error_response("", PERMISSION_DENIED),
        };
        self.org_chart_projection(snapshot, hidden).await
    }

    async fn org_chart_projection(&self, snapshot: ChartSnapshot, hidden: BTreeSet<String>) -> WsFrame {
        let mut reg = match tokio::time::timeout(
            std::time::Duration::from_millis(500), self.registry.write(),
        ).await {
            Ok(reg) => reg,
            Err(_) => return WsFrame::error_response("", "Organization is temporarily unavailable"),
        };
        if reg.scan().await.is_err() {
            return WsFrame::error_response("", "Organization is temporarily unavailable");
        }
        let listed = reg.list();
        let ctx = &snapshot.ctx;
        let listable: HashMap<&str, _> = listed.iter()
            .filter(|a| a.config.agent.status.is_listable(false))
            .filter(|a| ctx.is_admin() || !crate::machine_employee::requires_admin_for_id(
                &self.home_dir, &a.config.agent.name,
            ))
            .map(|a| (a.config.agent.name.as_str(), a)).collect();
        let full = super::agents_list_rpc::org_chart_full(&listable, &hidden, |name, a| {
            ctx.is_admin() || snapshot.scope == Scope::Company
                || ctx.has_agent_access(name, AccessLevel::Viewer)
                || (snapshot.scope == Scope::Own
                    && (snapshot.personal.get(name) == Some(&ctx.user_id)
                        || snapshot.avatars.get(name) == Some(&ctx.user_id)))
                || (snapshot.scope == Scope::Department && snapshot.department.as_deref()
                    .is_some_and(|d| d == a.config.agent.department))
        });
        let mut visible = full.clone();
        for name in &full {
            let mut cursor = *name;
            let mut seen = HashSet::new();
            while seen.insert(cursor) {
                let Some(agent) = listable.get(cursor) else { break; };
                let parent = agent.config.agent.reports_to.as_str();
                if !listable.contains_key(parent) { break; }
                visible.insert(parent);
                cursor = parent;
            }
        }
        let people_ids: BTreeSet<_> = snapshot.people.iter().map(|p| &p.id).collect();
        let mut departments: BTreeSet<String> = snapshot.people.iter()
            .filter_map(|p| p.department.clone().filter(|d| !d.is_empty())).collect();
        let mut agents = Vec::new();
        let mut agent_stubs = Vec::new();
        // Stable ordering makes browser and own-key responses identical.
        for name in visible.iter().copied().collect::<BTreeSet<_>>() {
            let cfg = &listable[name].config.agent;
            if !full.contains(name) {
                agent_stubs.push(json!({"name": cfg.name, "role": format!("{:?}", cfg.role).to_lowercase()}));
                continue;
            }
            let (kind, owner) = if let Some(owner) = snapshot.avatars.get(name) {
                ("avatar", Some(owner))
            } else if let Some(owner) = snapshot.self_created.get(name) {
                ("self_created", Some(owner))
            } else if let Some(owner) = snapshot.personal.get(name) {
                ("personal", Some(owner))
            } else { ("shared", None) };
            let responsible: Vec<_> = if kind == "shared" {
                snapshot.responsible.get(name).into_iter().flatten().collect()
            } else { Vec::new() };
            let mut row = json!({
                "name": cfg.name, "display_name": cfg.display_name, "department": cfg.department,
                "role": format!("{:?}", cfg.role).to_lowercase(),
                "status": format!("{:?}", cfg.status).to_lowercase(), "icon": cfg.icon,
                "reports_to": if visible.contains(cfg.reports_to.as_str()) { cfg.reports_to.as_str() } else { "" },
                "kind": kind, "responsible_user_ids": responsible,
            });
            if let Some(owner) = owner.filter(|owner| people_ids.contains(owner)) {
                row["owner_user_id"] = json!(owner);
            }
            if !cfg.department.is_empty() { departments.insert(cfg.department.clone()); }
            agents.push(row);
        }
        WsFrame::ok_response("", json!({
            "scope": if ctx.is_admin() { "admin" } else { snapshot.scope.as_str() },
            "scope_valid": snapshot.scope_valid,
            "departments": departments.into_iter().map(|name| json!({"name": name})).collect::<Vec<_>>(),
            "people": snapshot.people, "people_stubs": snapshot.people_stubs,
            "agents": agents, "agent_stubs": agent_stubs,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        home: tempfile::TempDir,
        db: Arc<UserDb>,
        handler: MethodHandler,
        ids: BTreeMap<&'static str, String>,
    }

    fn seed_agent(home: &Path, name: &str, department: &str, parent: &str) {
        let dir = home.join("agents").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent.toml"), format!(r#"
[agent]
name = "{name}"
display_name = "{name}"
role = "specialist"
status = "active"
trigger = ""
reports_to = "{parent}"
department = "{department}"
icon = "🤖"
[model]
preferred = "claude-sonnet-4-6"
fallback = "claude-haiku-4-5"
account_pool = ["main"]
[container]
timeout_ms = 1800000
max_concurrent = 1
readonly_project = true
additional_mounts = []
[heartbeat]
enabled = false
interval_seconds = 3600
max_concurrent_runs = 1
cron = ""
[budget]
monthly_limit_cents = 5000
warn_threshold_percent = 80
hard_stop = true
[permissions]
can_create_agents = false
can_send_cross_agent = false
can_modify_own_skills = false
can_modify_own_soul = false
can_schedule_tasks = false
allowed_channels = []
[evolution]
micro_reflection = false
meso_reflection = false
macro_reflection = false
"#)).unwrap();
    }

    fn set_scope(f: &Fixture, scope: &str) {
        std::fs::write(f.home.path().join("config.toml"), format!(
            "[org_chart]\nmember_scope='{scope}'\n[member_api_keys]\nenabled=true\n"
        )).unwrap();
    }

    async fn fixture() -> Fixture {
        let home = crate::fs_safe::private_test_home().unwrap();
        for (name, dept, parent) in [
            ("root", "other", ""), ("dept", "sales", "root"),
            ("bound", "other", "root"), ("outside", "other", ""),
            ("avatar", "sales", "root"), ("sc-own", "sales", "root"),
            ("personal-other", "other", ""),
        ] { seed_agent(home.path(), name, dept, parent); }
        let db = Arc::new(UserDb::new(&home.path().join("users.db")).unwrap());
        let mut ids = BTreeMap::new();
        for (name, role) in [("admin", UserRole::Admin), ("manager", UserRole::Manager),
            ("employee", UserRole::Employee), ("peer", UserRole::Employee),
            ("report", UserRole::Employee), ("outside", UserRole::Employee), ("gone", UserRole::Employee)] {
            ids.insert(name, db.create_user(&format!("{name}@private.invalid"), name,
                "org-chart-password-123", role).unwrap().id);
        }
        db.set_manager(&ids["manager"], Some(&ids["admin"])).unwrap();
        for name in ["employee", "report"] {
            db.set_manager(&ids[name], Some(&ids["manager"])).unwrap();
        }
        db.bind_agent(&ids["employee"], "bound", AccessLevel::Viewer).unwrap();
        db.bind_agent(&ids["employee"], "dept", AccessLevel::Owner).unwrap();
        db.bind_agent(&ids["outside"], "dept", AccessLevel::Owner).unwrap();
        let mut conn = rusqlite::Connection::open(home.path().join("users.db")).unwrap();
        for name in ["employee", "manager", "peer", "gone"] {
            conn.execute("UPDATE users SET department='sales' WHERE id=?1", [&ids[name]]).unwrap();
        }
        conn.execute("UPDATE users SET department='other', status='suspended' WHERE id=?1", [&ids["report"]]).unwrap();
        conn.execute("UPDATE users SET status='offboarded' WHERE id=?1", [&ids["gone"]]).unwrap();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
        for (agent, user) in [("avatar", "employee"), ("sc-own", "employee"), ("personal-other", "outside")] {
            duduclaw_auth::db::insert_personal_agent_in_transaction(&tx, agent, &ids[user]).unwrap();
            duduclaw_auth::db::bind_personal_owner_in_transaction(&tx, agent, &ids[user]).unwrap();
        }
        tx.execute("UPDATE users SET avatar_agent_id='avatar' WHERE id=?1", [&ids["employee"]]).unwrap();
        tx.execute("INSERT INTO member_self_created_agents(agent_name, owner_user_id, template_key,
            template_revision, created_at) VALUES('sc-own', ?1, 'fixture', 1, '2026-12-01')",
            [&ids["employee"]]).unwrap();
        tx.commit().unwrap();
        let handler = MethodHandler::new(home.path().into()).await;
        handler.set_user_db(db.clone(), Arc::new(JwtConfig::new(b"org-chart-test-secret-at-least-32-bytes"))).await;
        handler.set_test_edition(Some(duduclaw_core::EditionProfile::Enterprise)).await;
        let f = Fixture { home, db, handler, ids };
        set_scope(&f, "department");
        f
    }

    fn context(f: &Fixture, name: &str) -> UserContext {
        let mut ctx = f.db.live_user_context(&f.ids[name]).unwrap().unwrap();
        ctx.origin = duduclaw_auth::acl::ContextOrigin::DashboardSession;
        ctx
    }

    fn payload(frame: WsFrame) -> Value {
        let serialized = serde_json::to_string(&frame).unwrap();
        assert!(!serialized.contains("email"), "{serialized}");
        assert!(!serialized.contains("@private.invalid"), "{serialized}");
        match frame {
            WsFrame::Response { ok: true, payload: Some(value), .. } => value,
            other => panic!("expected success: {other:?}"),
        }
    }

    fn names(value: &Value, field: &str, key: &str) -> BTreeSet<String> {
        value[field].as_array().unwrap().iter().map(|p| p[key].as_str().unwrap().to_owned()).collect()
    }

    fn strings(values: &[&str]) -> BTreeSet<String> {
        values.iter().map(|s| (*s).to_owned()).collect()
    }

    fn denied(frame: WsFrame) {
        assert!(!serde_json::to_string(&frame).unwrap().contains("email"));
        assert!(matches!(frame, WsFrame::Response { ok: false, .. }), "{frame:?}");
    }

    #[tokio::test]
    async fn org_chart_rpc_role_scope_matrix_and_projection_whitelist() {
        let f = fixture().await;
        for who in ["admin", "manager", "employee"] {
            for scope in ["own", "department", "company"] {
                set_scope(&f, scope);
                let value = payload(f.handler.handle("org.chart", json!({"scope":"company", "department":"other"}), &context(&f, who)).await);
                assert_eq!(value["scope"], if who == "admin" { "admin" } else { scope });
                assert_eq!(value["scope_valid"], true);
                let all = &["admin", "manager", "employee", "peer", "report", "outside"][..];
                let expected = match (who, scope) {
                    ("admin", _) | (_, "company") => all,
                    ("manager", "own") => &["manager", "employee", "report"],
                    ("manager", "department") => &["manager", "employee", "peer", "report"],
                    ("employee", "department") => &["manager", "employee", "peer"],
                    _ => &["employee"],
                };
                assert_eq!(names(&value, "people", "display_name"), strings(expected), "{who}/{scope}");
                let expected_agents = if who == "admin" || scope == "company" {
                    strings(&["root", "dept", "bound", "outside", "avatar", "sc-own", "personal-other"])
                } else if who == "employee" {
                    strings(&["dept", "bound", "avatar", "sc-own"])
                } else if scope == "department" {
                    strings(&["dept", "avatar", "sc-own"])
                } else { BTreeSet::new() };
                assert_eq!(names(&value, "agents", "name"), expected_agents, "{who}/{scope}");
                for row in value["people"].as_array().unwrap() {
                    assert_eq!(row.as_object().unwrap().keys().cloned().collect::<BTreeSet<_>>(),
                        strings(&["id", "display_name", "role", "department", "manager_id", "status", "is_self"]));
                    assert_eq!(row["is_self"], row["id"] == f.ids[who]);
                    if row["id"] == f.ids["report"] { assert_eq!(row["status"], "suspended"); }
                }
                let visible = names(&value, "people", "id");
                for row in value["people_stubs"].as_array().unwrap() {
                    assert_eq!(row.as_object().unwrap().keys().cloned().collect::<BTreeSet<_>>(),
                        strings(&["id", "display_name", "role"]));
                    assert!(!visible.contains(row["id"].as_str().unwrap()));
                }
                for row in value["agents"].as_array().unwrap() {
                    if let Some(owner) = row.get("owner_user_id") {
                        assert!(visible.contains(owner.as_str().unwrap()));
                    }
                    for owner in row["responsible_user_ids"].as_array().unwrap() {
                        assert!(visible.contains(owner.as_str().unwrap()));
                    }
                    let expected_kind = match row["name"].as_str().unwrap() {
                        "avatar" => "avatar", "sc-own" => "self_created",
                        "personal-other" => "personal", _ => "shared",
                    };
                    assert_eq!(row["kind"], expected_kind);
                }
                if who == "employee" && scope == "own" {
                    assert_eq!(names(&value, "people_stubs", "display_name"), strings(&["manager"]));
                    let dept = value["agents"].as_array().unwrap().iter().find(|a| a["name"] == "dept").unwrap();
                    assert_eq!(dept["responsible_user_ids"], json!([f.ids["employee"]]));
                    assert_eq!(value["agent_stubs"], json!([{"name":"root", "role":"specialist"}]));
                }
            }
        }
    }

    #[tokio::test]
    async fn org_chart_rpc_live_department_and_unreadable_config_narrow_to_own() {
        let f = fixture().await;
        let stale = context(&f, "peer");
        assert_eq!(payload(f.handler.handle("org.chart", json!({}), &stale).await)["people"].as_array().unwrap().len(), 3);
        let conn = rusqlite::Connection::open(f.home.path().join("users.db")).unwrap();
        conn.execute("UPDATE users SET department=NULL WHERE id=?1", [&f.ids["peer"]]).unwrap();
        let value = payload(f.handler.handle("org.chart", json!({}), &stale).await);
        assert_eq!(value["scope"], "own");
        assert_eq!(names(&value, "people", "display_name"), strings(&["peer"]));
        conn.execute("UPDATE users SET department='sales' WHERE id=?1", [&f.ids["peer"]]).unwrap();
        let path = f.home.path().join("config.toml");
        for text in ["[broken", "[org_chart]\nmember_scope='everything'"] {
            std::fs::write(&path, text).unwrap();
            let value = payload(f.handler.handle("org.chart", json!({}), &stale).await);
            assert_eq!(value["scope"], "own");
            assert_eq!(value["scope_valid"], false);
            assert_eq!(names(&value, "people", "display_name"), strings(&["peer"]));
            assert!(value["agents"].as_array().unwrap().is_empty());
        }
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let value = payload(f.handler.handle_org_chart(&stale).await);
        assert_eq!(value["scope_valid"], false);
        assert_eq!(names(&value, "people", "display_name"), strings(&["peer"]));
    }

    #[tokio::test]
    async fn org_chart_rpc_own_key_is_callable_and_matches_browser() {
        let f = fixture().await;
        for who in ["employee", "manager"] {
            let browser = context(&f, who);
            let issued = f.db.member_key_create(&browser.user_id, "chart", 1,
                browser.credential_epoch, false, &[]).unwrap();
            let key = crate::member_keys::authenticate(f.home.path(), &f.db, &issued.secret).unwrap();
            for scope in ["own", "department", "company"] {
                set_scope(&f, scope);
                let web = payload(f.handler.handle("org.chart", json!({}), &browser).await);
                let keyed = payload(f.handler.handle("org.chart", json!({}), &key).await);
                assert_eq!(keyed, web, "{who}/{scope}");
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn org_chart_rpc_protected_personal_ancestors_are_only_stubs() {
        let f = fixture().await;
        seed_agent(f.home.path(), "dept", "sales", "personal-other");
        set_scope(&f, "company");
        for who in ["admin", "manager", "employee"] {
            let ctx = context(&f, who);
            let snapshot = chart_snapshot(f.home.path(), &ctx).unwrap();
            // Real protected ownership fixture, without changing process-wide flags.
            let hidden = crate::personal_visibility::hidden_from(f.home.path(), true, &ctx.user_id).unwrap();
            assert!(hidden.contains("personal-other"));
            let value = payload(f.handler.org_chart_projection(snapshot, hidden).await);
            assert!(!names(&value, "agents", "name").contains("personal-other"));
            assert_eq!(value["agent_stubs"], json!([{"name":"personal-other", "role":"specialist"}]));
            if who != "employee" {
                assert!(!names(&value, "agents", "name").contains("avatar"));
                assert!(!names(&value, "agents", "name").contains("sc-own"));
            }
        }
    }

    #[tokio::test]
    async fn org_chart_rpc_personal_edition_and_unreadable_authority_refuse() {
        let f = fixture().await;
        let ctx = context(&f, "employee");
        f.handler.set_test_edition(Some(duduclaw_core::EditionProfile::Personal)).await;
        for frame in [f.handler.handle("org.chart", json!({}), &ctx).await,
            f.handler.handle_org_chart(&ctx).await] {
            match frame {
                WsFrame::Response { ok: false, error: Some(error), .. } => {
                    assert!(!error.to_string().contains("email"));
                    assert_eq!(error["code"], "enterprise_edition_required");
                }
                other => panic!("expected edition refusal: {other:?}"),
            }
        }
        f.handler.set_test_edition(Some(duduclaw_core::EditionProfile::Enterprise)).await;
        let conn = rusqlite::Connection::open(f.home.path().join("users.db")).unwrap();
        conn.execute("UPDATE users SET status='suspended' WHERE id=?1", [&ctx.user_id]).unwrap();
        denied(f.handler.handle_org_chart(&ctx).await);
        conn.execute("UPDATE users SET status='active' WHERE id=?1", [&ctx.user_id]).unwrap();
        for table in ["users", "user_agent_bindings", "member_self_created_agents", "isolation_personal_agents"] {
            conn.execute_batch(&format!("ALTER TABLE {table} RENAME TO saved_{table}")).unwrap();
            denied(f.handler.handle_org_chart(&ctx).await);
            conn.execute_batch(&format!("ALTER TABLE saved_{table} RENAME TO {table}")).unwrap();
        }
        let guard = f.handler.registry.write().await;
        denied(f.handler.handle_org_chart(&ctx).await);
        drop(guard);
        std::fs::rename(f.home.path().join("agents"), f.home.path().join("saved-agents")).unwrap();
        std::fs::write(f.home.path().join("agents"), "not a directory").unwrap();
        denied(f.handler.handle_org_chart(&ctx).await);
    }

    #[tokio::test]
    async fn org_chart_rpc_machine_agents_are_admin_only_even_as_ancestors() {
        let f = fixture().await;
        set_scope(&f, "company");
        duduclaw_core::preset::install_system_operator_preset(f.home.path(), false).unwrap();
        duduclaw_core::preset::bind(f.home.path(), "root", &f.home.path().join("agents/root"),
            "system-operator", "test", "test").unwrap();
        for who in ["employee", "manager", "admin"] {
            let value = payload(f.handler.handle("org.chart", json!({}), &context(&f, who)).await);
            assert_eq!(names(&value, "agents", "name").contains("root"), who == "admin");
            assert!(!names(&value, "agent_stubs", "name").contains("root"));
            if who != "admin" {
                for row in value["agents"].as_array().unwrap() {
                    assert_ne!(row["reports_to"], "root");
                }
            }
        }
    }

    #[tokio::test]
    async fn org_chart_rpc_out_of_scope_owner_is_omitted_and_deleted_record_is_not_self_created() {
        let f = fixture().await;
        seed_agent(f.home.path(), "personal-other", "sales", "root");
        let conn = rusqlite::Connection::open(f.home.path().join("users.db")).unwrap();
        conn.execute("UPDATE member_self_created_agents SET deleted_at='2026-12-02' WHERE agent_name='sc-own'", []).unwrap();
        let value = payload(f.handler.handle("org.chart", json!({}), &context(&f, "employee")).await);
        let rows = value["agents"].as_array().unwrap();
        let other = rows.iter().find(|a| a["name"] == "personal-other").unwrap();
        assert_eq!(other["kind"], "personal");
        assert!(other.get("owner_user_id").is_none());
        assert_eq!(other["responsible_user_ids"], json!([]));
        assert_eq!(rows.iter().find(|a| a["name"] == "sc-own").unwrap()["kind"], "personal");
    }

    #[tokio::test]
    async fn org_chart_rpc_users_me_counts_active_and_suspended_only() {
        let f = fixture().await;
        assert_eq!(org_people_count(f.home.path()).unwrap(), 6);
        // users.me itself intentionally includes the caller's existing profile.
        match f.handler.handle_users_me(&context(&f, "employee")).await {
            WsFrame::Response { ok: true, payload: Some(value), .. } => assert_eq!(value["org_people_count"], 6),
            other => panic!("expected users.me success: {other:?}"),
        }
    }
}
