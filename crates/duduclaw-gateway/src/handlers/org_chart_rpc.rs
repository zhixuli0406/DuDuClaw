//! RM-215 combined chart. Only explicitly projected organization metadata leaves here.
use super::*;
use super::org_chart_settings_rpc::{org_chart_scope, Scope};
use duduclaw_auth::org_chart::{self, ChartPerson, ChartPersonStub};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

#[cfg(test)]
const TEST_CHART_BUDGET: std::time::Duration = std::time::Duration::from_secs(30);

// Tests extend the 500 ms budget to avoid parallel-load flakes; release builds always use the production budget.
fn rpc_chart_deadline() -> std::time::Instant {
    #[cfg(not(test))]
    { org_chart::chart_deadline() }
    #[cfg(test)]
    { std::time::Instant::now() + TEST_CHART_BUDGET }
}

struct ChartSnapshot {
    deadline: std::time::Instant,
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
fn chart_snapshot(home: &Path, ctx: &UserContext, deadline: std::time::Instant) -> Result<ChartSnapshot, String> {
    use crate::fs_safe::sqlite::{open_existing, Access};
    org_chart::check_deadline(deadline)?;
    let mut conn = open_existing(home, "users.db", Access::ReadOnly)?;
    // This is a fresh, unshared connection, closed at the end of this snapshot.
    // Never wait for locks: the default 5s busy timeout exceeds our total budget,
    // and progress callbacks do not run during a busy wait. No pool state changes.
    conn.busy_timeout(std::time::Duration::ZERO).map_err(org_chart::chart_sqlite_error)?;
    let mut sql_deadline = org_chart::ChartSqlDeadline::install(&mut conn, deadline)?;
    let tx = sql_deadline.connection().transaction().map_err(org_chart::chart_sqlite_error)?;
    let (live, scope, scope_valid, department, people, people_stubs, visible) =
        visible_people(home, ctx, &tx, deadline)?;
    let mut live = live;
    let personal = org_chart::personal_owner_map_until(&tx, deadline)?;
    let bindings = org_chart::chart_bindings_until(&tx, deadline)?;
    let avatars = org_chart::current_avatar_map_until(&tx, &personal, &bindings, deadline)?;
    let self_created = org_chart::self_created_owner_map_until(&tx, deadline)?;
    let mut responsible: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (user, agent, level) in bindings {
        org_chart::check_deadline(deadline)?;
        let level: AccessLevel = level.parse()?;
        if user == live.user_id { live.agent_access.insert(agent.clone(), level); }
        if level == AccessLevel::Owner && visible.contains(&user) {
            responsible.entry(agent).or_default().insert(user);
        }
    }
    org_chart::check_deadline(deadline)?;
    tx.commit().map_err(org_chart::chart_sqlite_error)?;
    org_chart::check_deadline(deadline)?;
    Ok(ChartSnapshot { deadline, ctx: live, scope, scope_valid, department, people, people_stubs,
        personal, avatars, self_created, responsible })
}

type VisiblePeople = (UserContext, Scope, bool, Option<String>, Vec<ChartPerson>,
    Vec<ChartPersonStub>, BTreeSet<String>);

/// Shared authority and scope projection for org.chart and users.me.
fn visible_people(home: &Path, ctx: &UserContext, tx: &rusqlite::Connection,
    deadline: std::time::Instant) -> Result<VisiblePeople, String> {
    let people = org_chart::chart_people_until(tx, deadline)?;
    let caller = people.iter().find(|p| p.id == ctx.user_id).ok_or(PERMISSION_DENIED)?;
    org_chart::check_deadline(deadline)?;
    let (must_change, epoch): (bool, u64) = tx.query_row(
        "SELECT must_change_password, credential_epoch FROM users WHERE id=?1",
        [&ctx.user_id], |row| Ok((row.get(0)?, row.get(1)?)),
    ).map_err(org_chart::chart_sqlite_error)?;
    if caller.status != duduclaw_auth::UserStatus::Active || must_change || epoch != ctx.credential_epoch {
        return Err(PERMISSION_DENIED.into());
    }
    org_chart::check_deadline(deadline)?;
    let mut live = ctx.clone();
    live.role = caller.role;
    live.agent_access.clear();
    live.team_access.clear();
    let department = caller.department.clone().filter(|d| !d.is_empty());
    let (scope, scope_valid) = org_chart_scope(home);
    org_chart::check_deadline(deadline)?;
    let scope = if scope == Scope::Department && department.is_none() { Scope::Own } else { scope };
    let mut visible: BTreeSet<String> = people.iter().filter(|p| live.is_admin()
        || p.id == live.user_id || scope == Scope::Company
        || (scope == Scope::Department && p.department.as_ref() == department.as_ref()))
        .map(|p| p.id.clone()).collect();
    if live.role == UserRole::Manager {
        // Only active managers relay active reports, bounded by MAX_ORG_DEPTH.
        let mut frontier = BTreeSet::from([live.user_id.clone()]);
        let mut visited = frontier.clone();
        for _ in 0..duduclaw_auth::org::MAX_ORG_DEPTH {
            org_chart::check_deadline(deadline)?;
            let children: Vec<_> = people.iter().filter(|p| !visited.contains(&p.id)
                && p.manager_id.as_ref().is_some_and(|id| frontier.contains(id))).collect();
            frontier.clear();
            for child in children {
                org_chart::check_deadline(deadline)?;
                visible.insert(child.id.clone());
                visited.insert(child.id.clone());
                if child.role.at_least(UserRole::Manager) { frontier.insert(child.id.clone()); }
            }
            if frontier.is_empty() { break; }
        }
    }
    let ids: Vec<_> = visible.iter().cloned().collect();
    let people_stubs = org_chart::people_chain_stubs_from_rows_until(&people, &ids,
        if scope == Scope::Own { 1 } else { duduclaw_auth::org::MAX_ORG_DEPTH }, deadline)?;
    let shown: BTreeSet<_> = ids.iter().chain(people_stubs.iter().map(|p| &p.id)).collect();
    let mut people: Vec<ChartPerson> = people.into_iter().filter(|p| visible.contains(&p.id))
        .map(|p| ChartPerson { id: p.id, display_name: p.display_name, role: p.role,
            department: p.department, manager_id: p.manager_id, is_self: false }).collect();
    for person in &mut people {
        org_chart::check_deadline(deadline)?;
        person.is_self = person.id == live.user_id;
        if person.manager_id.as_ref().is_some_and(|id| !shown.contains(id)) {
            person.manager_id = None;
        }
    }
    org_chart::check_deadline(deadline)?;
    check_node_count(people.len() + people_stubs.len())?;
    Ok((live, scope, scope_valid, department, people, people_stubs, visible))
}

/// Count full active people only, never ancestor stubs. Errors become null in users.me.
pub(super) fn org_people_count(home: &Path, ctx: &UserContext) -> Result<usize, String> {
    let deadline = rpc_chart_deadline();
    let mut conn = crate::fs_safe::sqlite::open_existing(home, "users.db",
        crate::fs_safe::sqlite::Access::ReadOnly)?;
    // Like chart_snapshot, this owns a dedicated connection; never wait for locks.
    conn.busy_timeout(std::time::Duration::ZERO).map_err(org_chart::chart_sqlite_error)?;
    let mut sql_deadline = org_chart::ChartSqlDeadline::install(&mut conn, deadline)?;
    let tx = sql_deadline.connection().transaction().map_err(org_chart::chart_sqlite_error)?;
    visible_people(home, ctx, &tx, deadline).map(|(_, _, _, _, people, _, _)| people.len())
}

fn check_node_count(count: usize) -> Result<(), String> {
    if count > org_chart::MAX_CHART_NODES { Err(org_chart::CHART_TOO_LARGE.into()) } else { Ok(()) }
}

fn chart_error(code: &str) -> WsFrame {
    WsFrame::Response { id: String::new(), ok: false, payload: None,
        error: Some(json!({"code": code, "message": if code == org_chart::CHART_TOO_LARGE {
            "組織圖超過 2000 個節點，請縮小可見範圍後再試。"
        } else { "組織圖暫時無法讀取，請稍後再試。" }})) }
}

impl MethodHandler {
    pub(crate) async fn handle_org_chart(&self, ctx: &UserContext) -> WsFrame {
        let deadline = rpc_chart_deadline();
        match tokio::time::timeout_at(tokio::time::Instant::from_std(deadline),
            self.handle_org_chart_until(ctx, deadline)).await {
            Ok(_) if org_chart::check_deadline(deadline).is_err() => chart_error(org_chart::CHART_TIMEOUT),
            Ok(frame) => frame,
            Err(_) => chart_error(org_chart::CHART_TIMEOUT),
        }
    }

    async fn handle_org_chart_until(&self, ctx: &UserContext, deadline: std::time::Instant) -> WsFrame {
        if self.resolve_edition_profile().await.is_personal() {
            return super::gates::enterprise_only_reject_frame();
        }
        if self.user_db.read().await.is_none() {
            return WsFrame::error_response("", PERMISSION_DENIED);
        }
        let (home, caller) = (self.home_dir.clone(), ctx.clone());
        let snapshot = match tokio::task::spawn_blocking(move || chart_snapshot(&home, &caller, deadline)).await {
            Ok(Ok(snapshot)) => snapshot,
            Ok(Err(error)) if error == org_chart::CHART_TOO_LARGE => return chart_error(org_chart::CHART_TOO_LARGE),
            Ok(Err(error)) if error == org_chart::CHART_TIMEOUT => return chart_error(org_chart::CHART_TIMEOUT),
            _ => return WsFrame::error_response("", PERMISSION_DENIED),
        };
        let hidden = match self.personal_hidden_agents(&snapshot.ctx).await {
            Ok(hidden) => hidden,
            Err(_) => return WsFrame::error_response("", PERMISSION_DENIED),
        };
        self.org_chart_projection(snapshot, hidden).await
    }

    async fn org_chart_projection(&self, snapshot: ChartSnapshot, hidden: BTreeSet<String>) -> WsFrame {
        let deadline = snapshot.deadline;
        match tokio::time::timeout_at(tokio::time::Instant::from_std(deadline),
            self.org_chart_projection_bounded(snapshot, hidden)).await {
            Ok(_) if org_chart::check_deadline(deadline).is_err() => chart_error(org_chart::CHART_TIMEOUT),
            Ok(frame) => frame,
            Err(_) => chart_error("org_chart_timeout"),
        }
    }

    async fn org_chart_projection_bounded(&self, snapshot: ChartSnapshot, hidden: BTreeSet<String>) -> WsFrame {
        let deadline = snapshot.deadline;
        if org_chart::check_deadline(deadline).is_err() { return chart_error(org_chart::CHART_TIMEOUT); }
        let mut reg = self.registry.write().await;
        if reg.scan().await.is_err() {
            return WsFrame::error_response("", "Organization is temporarily unavailable");
        }
        if org_chart::check_deadline(deadline).is_err() { return chart_error(org_chart::CHART_TIMEOUT); }
        let listed = reg.list();
        // Bound projection work even when every input would be outside the caller's scope.
        if check_node_count(listed.len()).is_err() { return chart_error(org_chart::CHART_TOO_LARGE); }
        if std::time::Instant::now() >= deadline { return chart_error("org_chart_timeout"); }
        let ctx = &snapshot.ctx;
        let mut listable: HashMap<&str, _> = HashMap::new();
        for agent in &listed {
            if org_chart::check_deadline(deadline).is_err() { return chart_error(org_chart::CHART_TIMEOUT); }
            if agent.config.agent.status.is_listable(false)
                && (ctx.is_admin() || !crate::machine_employee::requires_admin_for_id(
                    &self.home_dir, &agent.config.agent.name)) {
                listable.insert(agent.config.agent.name.as_str(), agent);
            }
        }
        let full = super::agents_list_rpc::org_chart_full(&listable, &hidden, |name, a| {
            ctx.is_admin() || snapshot.scope == Scope::Company
                || ctx.has_agent_access(name, AccessLevel::Viewer)
                || (snapshot.scope == Scope::Own
                    && (snapshot.personal.get(name) == Some(&ctx.user_id)
                        || snapshot.avatars.get(name) == Some(&ctx.user_id)))
                || (snapshot.scope == Scope::Department && snapshot.department.as_deref()
                    .is_some_and(|d| d == a.config.agent.department))
        });
        if org_chart::check_deadline(deadline).is_err() { return chart_error(org_chart::CHART_TIMEOUT); }
        let mut visible = full.clone();
        for name in &full {
            if org_chart::check_deadline(deadline).is_err() { return chart_error(org_chart::CHART_TIMEOUT); }
            let mut cursor = *name;
            let mut seen = HashSet::new();
            for _ in 0..duduclaw_auth::org::MAX_ORG_DEPTH {
                if org_chart::check_deadline(deadline).is_err() { return chart_error(org_chart::CHART_TIMEOUT); }
                if !seen.insert(cursor) { break; }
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
            if org_chart::check_deadline(deadline).is_err() { return chart_error(org_chart::CHART_TIMEOUT); }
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
        if check_node_count(snapshot.people.len() + snapshot.people_stubs.len()
            + agents.len() + agent_stubs.len() + departments.len()).is_err() {
            return chart_error(org_chart::CHART_TOO_LARGE);
        }
        if std::time::Instant::now() >= deadline { return chart_error("org_chart_timeout"); }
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
        home: crate::fs_safe::GatewayTestHome,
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
        let home = crate::fs_safe::gateway_private_test_home();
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
                let all = &["admin", "manager", "employee", "peer", "outside"][..];
                let expected = match (who, scope) {
                    ("admin", _) | (_, "company") => all,
                    ("manager", "own") => &["manager", "employee"],
                    ("manager", "department") => &["manager", "employee", "peer"],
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
                        strings(&["id", "display_name", "role", "department", "manager_id", "is_self"]));
                    assert_eq!(row["is_self"], row["id"] == f.ids[who]);
                    assert!(row.get("status").is_none());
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
        for text in ["", "[org_chart]\n", "[broken", "[org_chart]\nmember_scope='everything'"] {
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
            let snapshot = chart_snapshot(f.home.path(), &ctx, rpc_chart_deadline()).unwrap();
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
        // Suspension invalidated the earlier credential epoch; test the registry timeout with a live caller.
        let ctx = context(&f, "employee");
        let mut snapshot = chart_snapshot(f.home.path(), &ctx, rpc_chart_deadline()).unwrap();
        let guard = f.handler.registry.write().await;
        snapshot.deadline = std::time::Instant::now() + std::time::Duration::from_millis(200);
        denied(f.handler.org_chart_projection(snapshot, BTreeSet::new()).await);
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
            "system-operator", "test", "test", |_, _| Ok(|| Ok(()))).unwrap();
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
    async fn org_chart_rpc_users_me_count_matches_active_scoped_people() {
        let f = fixture().await;
        for who in ["employee", "manager", "admin"] {
            for scope in ["own", "department", "company"] {
                set_scope(&f, scope);
                let ctx = context(&f, who);
                let chart = payload(f.handler.handle_org_chart(&ctx).await);
                let expected = chart["people"].as_array().unwrap().len();
                let count = match (who, scope) {
                    ("admin", _) | (_, "company") => 5,
                    (_, "department") => 3,
                    ("manager", "own") => 2,
                    _ => 1,
                };
                assert_eq!(expected, count);
                assert_eq!(org_people_count(f.home.path(), &ctx).unwrap(), expected);
                match f.handler.handle_users_me(&ctx).await {
                    WsFrame::Response { ok: true, payload: Some(value), .. } => assert_eq!(value["org_people_count"], expected),
                    other => panic!("expected users.me success: {other:?}"),
                }
            }
        }
        std::fs::write(f.home.path().join("config.toml"), "").unwrap();
        assert_eq!(org_people_count(f.home.path(), &context(&f, "employee")).unwrap(), 1);
        // Count failure is explicitly null while the user's existing profile remains usable.
        let conn = rusqlite::Connection::open(f.home.path().join("users.db")).unwrap();
        conn.execute("UPDATE users SET role='unknown' WHERE id=?1", [&f.ids["peer"]]).unwrap();
        match f.handler.handle_users_me(&context(&f, "employee")).await {
            WsFrame::Response { ok: true, payload: Some(value), .. } => assert!(value["org_people_count"].is_null()),
            other => panic!("expected users.me success: {other:?}"),
        }
    }

    #[tokio::test]
    async fn org_chart_rpc_suspended_manager_is_not_an_ancestor_stub() {
        let f = fixture().await;
        set_scope(&f, "own");
        let ctx = context(&f, "employee");
        let conn = rusqlite::Connection::open(f.home.path().join("users.db")).unwrap();
        conn.execute("UPDATE users SET status='suspended' WHERE id=?1", [&f.ids["manager"]]).unwrap();
        let chart = payload(f.handler.handle_org_chart(&ctx).await);
        assert!(chart["people_stubs"].as_array().unwrap().is_empty());
        assert!(chart["people"][0]["manager_id"].is_null());
        assert_eq!(org_people_count(f.home.path(), &ctx).unwrap(), 1);
    }

    #[test]
    fn org_chart_rpc_node_limit_has_a_stable_error_code() {
        assert!(check_node_count(2000).is_ok());
        assert_eq!(check_node_count(2001).unwrap_err(), org_chart::CHART_TOO_LARGE);
        match chart_error(org_chart::CHART_TOO_LARGE) {
            WsFrame::Response { ok: false, error: Some(error), .. } => assert_eq!(error["code"], "org_chart_too_large"),
            other => panic!("expected limit error: {other:?}"),
        }
    }

    #[tokio::test]
    async fn org_chart_rpc_ai_ancestors_stop_at_max_depth() {
        let f = fixture().await;
        set_scope(&f, "own");
        for n in 0..12 {
            seed_agent(f.home.path(), &format!("chain-{n}"), "other", &format!("chain-{}", n + 1));
        }
        f.db.bind_agent(&f.ids["employee"], "chain-0", AccessLevel::Viewer).unwrap();
        let chart = payload(f.handler.handle_org_chart(&context(&f, "employee")).await);
        let stubs = names(&chart, "agent_stubs", "name");
        assert!(stubs.contains("chain-8"));
        assert!(!stubs.contains("chain-9"));
    }

    #[tokio::test]
    async fn org_chart_rpc_registry_lock_obeys_projection_timeout() {
        let f = fixture().await;
        let mut snapshot = chart_snapshot(f.home.path(), &context(&f, "employee"), rpc_chart_deadline()).unwrap();
        let _lock = f.handler.registry.write().await;
        snapshot.deadline = std::time::Instant::now() + std::time::Duration::from_millis(200);
        let frame = f.handler.org_chart_projection(snapshot, BTreeSet::new()).await;
        match frame {
            WsFrame::Response { ok: false, error: Some(error), .. } => assert_eq!(error["code"], "org_chart_timeout"),
            other => panic!("expected timeout: {other:?}"),
        }
    }
}
