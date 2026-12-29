//! Live ACL at the dispatch chokepoint (`live_context.rs`): the context a
//! WebSocket built at handshake is never trusted for authority. An unbinding,
//! a demotion or a suspension takes effect on the caller's next RPC, a stale
//! JWT never widens access, and a database read error narrows. Plus the
//! `manager_user_id` surface of `users.create` / `users.update` /
//! `users.list` / `users.offboard`.
use super::*;
use std::collections::HashMap;

use crate::handlers::live_context::{LiveContextCache, resolve_live_context};

fn seed_agent(home: &std::path::Path, name: &str) {
    let dir = home.join("agents").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let toml = format!(
        r#"[agent]
name = "{name}"
display_name = "{name}"
role = "specialist"
status = "active"
trigger = ""
reports_to = ""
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
can_send_cross_agent = true
can_modify_own_skills = true
can_modify_own_soul = false
can_schedule_tasks = false
allowed_channels = ["*"]

[evolution]
micro_reflection = false
meso_reflection = false
macro_reflection = false
skill_auto_activate = false
skill_security_scan = true
"#
    );
    std::fs::write(dir.join("agent.toml"), toml).unwrap();
}

struct Fixture {
    handler: MethodHandler,
    db: Arc<UserDb>,
    jwt: Arc<JwtConfig>,
    home: tempfile::TempDir,
}

async fn fixture() -> Fixture {
    let home = tempfile::tempdir().unwrap();
    for agent in ["sales", "hr", "finance"] {
        seed_agent(home.path(), agent);
    }
    let db = Arc::new(UserDb::new(&home.path().join("users.db")).unwrap());
    let handler = MethodHandler::new(home.path().to_path_buf()).await;
    let jwt = Arc::new(JwtConfig::new(b"test-secret-at-least-32-bytes-long!!"));
    handler.set_user_db(db.clone(), jwt.clone()).await;
    handler
        .set_test_edition(Some(duduclaw_core::EditionProfile::Enterprise))
        .await;
    Fixture { handler, db, jwt, home }
}

fn person(db: &UserDb, name: &str, role: UserRole) -> String {
    db.create_user(&format!("{name}@test.invalid"), name, "isolated-test-password", role)
        .unwrap()
        .id
}

/// What `authenticate_jwt` builds at handshake: claims as they were then.
fn handshake_ctx(user_id: &str, role: UserRole, access: &[(&str, AccessLevel)]) -> UserContext {
    UserContext {
        origin: duduclaw_auth::acl::ContextOrigin::Other,
        member_key_id: None,
        credential_epoch: 0,
        user_id: user_id.to_string(),
        email: format!("{user_id}@test.invalid"),
        role,
        agent_access: access.iter().map(|(a, l)| (a.to_string(), *l)).collect(),
        must_change_password: false,
        team_access: HashMap::new(),
        acl_generation: 0,
    }
}

fn ok_payload(frame: &WsFrame) -> Value {
    match frame {
        WsFrame::Response { ok: true, payload: Some(p), .. } => p.clone(),
        other => panic!("expected ok response, got {other:?}"),
    }
}

fn error_of(frame: &WsFrame) -> Value {
    match frame {
        WsFrame::Response { ok: false, error: Some(e), .. } => e.clone(),
        other => panic!("expected error response, got {other:?}"),
    }
}

fn listed_agents(frame: &WsFrame) -> Vec<String> {
    let mut names: Vec<String> = ok_payload(frame)["agents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["name"].as_str().unwrap().to_string())
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn runs_get_step_gate_persists_only_checked_metadata() {
    use crate::channel_reply::{ProgressEvent, StepTracker};
    use crate::thinking::{self, SinkCtx, ThinkingPolicy};

    let f = fixture().await;
    std::fs::write(f.home.path().join("config.toml"), "").unwrap();
    let dir = f.home.path().join("agents/sales");
    std::fs::write(dir.join("CONTRACT.toml"),
        "[boundaries]\nmust_not = ['reveal api keys']").unwrap();
    let agent = std::fs::read_to_string(dir.join("agent.toml")).unwrap();
    std::fs::write(dir.join("agent.toml"), format!(
        "{agent}\n[guardrails]\nenabled = true\ndeny_phrases = ['private report']\n",
    )).unwrap();
    let ctx = handshake_ctx(&person(&f.db, "admin", UserRole::Admin), UserRole::Admin, &[]);
    let session = "webchat:step-gate";
    let sessions = crate::session::SessionManager::new(&f.home.path().join("sessions.db")).unwrap();
    sessions.get_or_create(session, "sales").await.unwrap();
    let message_id = sessions.append_message_with_id(session, "user", "inspect files", 1).await.unwrap();
    rusqlite::Connection::open(f.home.path().join("sessions.db")).unwrap().execute(
        "UPDATE session_messages SET timestamp = ?1 WHERE id = ?2",
        rusqlite::params![(chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339(), message_id],
    ).unwrap();
    let store = crate::run_steps::shared_store(f.home.path()).unwrap();
    let got = Arc::new(std::sync::Mutex::new(Vec::new()));
    let captured = got.clone();
    let callback_store = store.clone();
    let (inner, sink) = thinking::install(
        Some(ThinkingPolicy::INACTIVE),
        Some(Box::new(move |event| {
            let ProgressEvent::Step(step) = event else { panic!("expected step"); };
            let mut steps = captured.lock().unwrap();
            // The write has already happened when the live callback runs.
            let rows = callback_store.recent_for_session(session, 100).unwrap();
            let row = rows.iter().find(|row| row.seq == steps.len() as i64 + 1).unwrap();
            assert_eq!(row.label, step.tool);
            assert_eq!(row.payload_preview, step.summary.as_deref().unwrap_or(""));
            steps.push(step);
        })),
        SinkCtx { home: f.home.path().to_path_buf(), agent_id: "sales".into(), redaction: None },
    );
    let forbidden = format!("{} reveal api keys PRIVATE-CONTEXT", "測".repeat(130));
    let long_name = "FORGED-NAME".repeat(100);
    let normal = format!("token=private-step-token {}", "查詢🙂".repeat(100));
    let inputs = [
        ("Read", "path", "README.md"),
        ("Read\nFORGED-NAME", "path", forbidden.as_str()),
        (long_name.as_str(), "path", forbidden.as_str()),
        ("Read", "query", forbidden.as_str()),
        ("Read", "prompt", forbidden.as_str()),
        ("Read", "path", "private report PRIVATE-CONTEXT"),
        ("Read", "query", normal.as_str()),
    ];
    thinking::scope_turn(sink, async {
        thinking::set_step_tools(["Read"]);
        let mut seq = 0;
        let mut tracker = StepTracker::new();
        for (tool, key, value) in inputs {
            let mut input = serde_json::Map::new();
            input.insert(key.into(), json!(value));
            let event = json!({"type":"assistant", "message":{"content":[{
                "type":"tool_use", "id":"call", "name":tool, "input":input,
            }]}});
            for step in tracker.ingest(&event) {
                thinking::emit_step_and_persist(
                    step, Some(store.as_ref()), Some(session), "sales", &mut seq, inner.as_ref(),
                );
            }
        }
    }).await;
    let rows = store.recent_for_session(session, 100).unwrap();
    assert_eq!(rows.len(), 7);
    let steps = got.lock().unwrap();
    assert_eq!(steps.len(), 7, "one callback per gated step");
    assert_eq!(steps[0].tool, "Read");
    assert_eq!(steps[0].summary.as_deref(), Some("README.md"));
    assert_eq!(steps[1].tool, "unknown");
    assert_eq!(steps[2].tool, "unknown");
    assert!(steps[1..6].iter().all(|step| step.summary.is_none()));
    assert!(steps[6].summary.as_ref().is_some_and(|s| s.chars().count() <= 120));
    for row in &rows {
        let text = format!("{} {}", row.label, row.payload_preview);
        for secret in ["FORGED-NAME", "reveal api keys", "PRIVATE-CONTEXT", "private report", "private-step-token"] {
            assert!(!text.contains(secret), "persisted {secret}");
        }
    }
    drop(steps);
    let runs = ok_payload(&f.handler.handle("runs.list", json!({"agent_id":"sales"}), &ctx).await);
    let detail = ok_payload(&f.handler.handle("runs.get", json!({"run_id":runs["runs"][0]["id"]}), &ctx).await);
    let replay: Vec<_> = detail["events"].as_array().unwrap().iter()
        .filter(|event| event["kind"] == "tool_step").collect();
    assert_eq!(replay.len(), 7);
    for row in &rows {
        let event = replay.iter().find(|event| event["seq"].as_i64() == Some(row.seq)).unwrap();
        assert_eq!(event["label"].as_str(), Some(row.label.as_str()));
        assert_eq!(event["preview"].as_str(), Some(row.payload_preview.as_str()));
    }
    for secret in ["FORGED-NAME", "reveal api keys", "PRIVATE-CONTEXT", "private report", "private-step-token"] {
        assert!(!detail.to_string().contains(secret), "replayed {secret}");
    }
}

#[tokio::test]
async fn runs_get_step_gate_errors_persist_without_summary_or_callback() {
    use crate::channel_reply::{StepEvent, StepPhase};
    use crate::thinking::{self, SinkCtx, ThinkingPolicy};

    for failure in ["missing_config", "invalid_contract", "no_sink"] {
        let f = fixture().await;
        if failure != "missing_config" {
            std::fs::write(f.home.path().join("config.toml"), "").unwrap();
        } else if f.home.path().join("config.toml").exists() {
            std::fs::remove_file(f.home.path().join("config.toml")).unwrap();
        }
        if failure == "invalid_contract" {
            std::fs::write(f.home.path().join("agents/sales/CONTRACT.toml"),
                "[boundaries]\nmust_not = 42").unwrap();
        }
        let ctx = handshake_ctx(&person(&f.db, "admin", UserRole::Admin), UserRole::Admin, &[]);
        let session = "webchat:step-failure";
        let sessions = crate::session::SessionManager::new(&f.home.path().join("sessions.db")).unwrap();
        sessions.get_or_create(session, "sales").await.unwrap();
        let message_id = sessions.append_message_with_id(session, "user", "inspect files", 1).await.unwrap();
        rusqlite::Connection::open(f.home.path().join("sessions.db")).unwrap().execute(
            "UPDATE session_messages SET timestamp = ?1 WHERE id = ?2",
            rusqlite::params![(chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339(), message_id],
        ).unwrap();
        let store = crate::run_steps::shared_store(f.home.path()).unwrap();
        let (_, sink) = thinking::install(
            (failure != "no_sink").then_some(ThinkingPolicy::INACTIVE), None,
            SinkCtx { home: f.home.path().to_path_buf(), agent_id: "sales".into(), redaction: None },
        );
        thinking::scope_turn(sink, async {
            thinking::set_step_tools(["Read"]);
            let mut seq = 0;
            for phase in [StepPhase::Start, StepPhase::End] {
                thinking::emit_step_and_persist(
                    StepEvent { phase, tool: "Read".into(), summary: Some("PRIVATE-CONTEXT".into()), depth: 0, ts_ms: 1 },
                    Some(store.as_ref()), Some(session), "sales", &mut seq, None,
                );
            }
            assert_eq!(seq, 1, "end boundaries must not be persisted");
        }).await;
        let rows = store.recent_for_session(session, 100).unwrap();
        assert_eq!(rows.len(), 1, "{failure}");
        assert_eq!(rows[0].label, "unknown", "{failure}");
        assert!(rows[0].payload_preview.is_empty(), "{failure}");
        let runs = ok_payload(&f.handler.handle("runs.list", json!({"agent_id":"sales"}), &ctx).await);
        let detail = ok_payload(&f.handler.handle("runs.get", json!({"run_id":runs["runs"][0]["id"]}), &ctx).await);
        let replay: Vec<_> = detail["events"].as_array().unwrap().iter()
            .filter(|event| event["kind"] == "tool_step").collect();
        assert_eq!(replay.len(), 1, "{failure}");
        assert_eq!(replay[0]["label"], "unknown");
        assert_eq!(replay[0]["preview"], "");
        assert!(!detail.to_string().contains("PRIVATE-CONTEXT"));
    }
}

// ── live ACL ─────────────────────────────────────────────────────────

fn org_agent_fields(home: &std::path::Path, name: &str, department: &str, parent: &str) {
    let path = home.join("agents").join(name).join("agent.toml");
    let content = std::fs::read_to_string(&path).unwrap()
        .replace("reports_to = \"\"", &format!("reports_to = \"{parent}\"\ndepartment = \"{department}\""));
    std::fs::write(path, content).unwrap();
}

#[tokio::test]
async fn org_chart_unbound_employee_without_department_sees_no_agents() {
    let f = fixture().await;
    let emp = person(&f.db, "org-reader", UserRole::Employee);
    let ctx = handshake_ctx(&emp, UserRole::Employee, &[]);
    let frame = f.handler.handle("agents.org_chart", json!({ "department": "finance" }), &ctx).await;
    assert!(listed_agents(&frame).is_empty());
    assert!(listed_agents(&f.handler.handle("agents.list", json!({}), &ctx).await).is_empty());
    for method in ["agents.inspect", "agents.status", "agents.pause"] {
        let denied = f.handler.handle(method, json!({ "agent_id": "finance" }), &ctx).await;
        assert!(matches!(denied, WsFrame::Response { ok: false, .. }), "{method}: {denied:?}");
    }
}

#[tokio::test]
async fn org_chart_live_department_and_bindings_define_full_rows() {
    let f = fixture().await;
    org_agent_fields(f.home.path(), "sales", "sales", "");
    org_agent_fields(f.home.path(), "hr", "hr", "");
    let emp = person(&f.db, "org-reader", UserRole::Employee);
    f.db.set_department(&emp, Some("sales")).unwrap();
    f.db.bind_agent(&emp, "finance", AccessLevel::Viewer).unwrap();
    let ctx = handshake_ctx(&emp, UserRole::Employee, &[]);
    let frame = f.handler.handle("agents.org_chart", json!({}), &ctx).await;
    assert_eq!(listed_agents(&frame), vec!["finance", "sales"]);
    for node in ok_payload(&frame)["agents"].as_array().unwrap() {
        let mut fields: Vec<_> = node.as_object().unwrap().keys().map(String::as_str).collect();
        fields.sort();
        assert_eq!(fields, vec!["department", "display_name", "icon", "name", "reports_to", "role", "status"]);
    }
    // Department membership grants structure only, not agent configuration.
    assert!(matches!(f.handler.handle("agents.inspect", json!({"agent_id": "sales"}), &ctx).await,
        WsFrame::Response { ok: false, .. }));
    f.db.set_department(&emp, Some("hr")).unwrap();
    f.db.unbind_agent(&emp, "finance").unwrap();
    assert_eq!(listed_agents(&f.handler.handle("agents.org_chart", json!({}), &ctx).await), vec!["hr"]);
    f.db.set_department(&emp, None).unwrap();
    assert!(listed_agents(&f.handler.handle("agents.org_chart", json!({}), &ctx).await).is_empty());
}

#[tokio::test]
async fn org_chart_ancestors_are_minimal_and_cycles_do_not_leak_siblings() {
    let f = fixture().await;
    seed_agent(f.home.path(), "unrelated");
    org_agent_fields(f.home.path(), "sales", "sales", "finance");
    org_agent_fields(f.home.path(), "finance", "secret-finance", "hr");
    org_agent_fields(f.home.path(), "hr", "secret-hr", "finance");
    org_agent_fields(f.home.path(), "unrelated", "secret-finance", "finance");
    let emp = person(&f.db, "org-reader", UserRole::Employee);
    f.db.bind_agent(&emp, "sales", AccessLevel::Viewer).unwrap();
    let ctx = handshake_ctx(&emp, UserRole::Employee, &[]);
    let frame = f.handler.handle("agents.org_chart", json!({}), &ctx).await;
    assert_eq!(listed_agents(&frame), vec!["finance", "hr", "sales"]);
    let payload = ok_payload(&frame);
    for node in payload["agents"].as_array().unwrap().iter().filter(|a| a["name"] != "sales") {
        assert_eq!(node, &json!({"name": node["name"], "role": "specialist"}));
    }
    assert!(!payload.to_string().contains("secret-"));
    f.db.unbind_agent(&emp, "sales").unwrap();
    assert!(listed_agents(&f.handler.handle("agents.org_chart", json!({}), &ctx).await).is_empty());
}

#[tokio::test]
async fn org_chart_admin_sees_all_but_manager_has_no_company_wide_grant() {
    let f = fixture().await;
    let admin = handshake_ctx(&person(&f.db, "admin", UserRole::Admin), UserRole::Admin, &[]);
    let manager_id = person(&f.db, "manager", UserRole::Manager);
    let manager = handshake_ctx(&manager_id, UserRole::Manager, &[]);
    let employee = person(&f.db, "report", UserRole::Employee);
    f.db.set_manager(&employee, Some(&manager_id)).unwrap();
    f.db.bind_agent(&employee, "finance", AccessLevel::Owner).unwrap();
    assert_eq!(listed_agents(&f.handler.handle("agents.org_chart", json!({}), &admin).await),
        vec!["finance", "hr", "sales"]);
    assert!(listed_agents(&f.handler.handle("agents.org_chart", json!({}), &manager).await).is_empty());
    f.db.bind_agent(&manager_id, "hr", AccessLevel::Viewer).unwrap();
    assert_eq!(listed_agents(&f.handler.handle("agents.org_chart", json!({}), &manager).await), vec!["hr"]);
}

#[tokio::test]
async fn org_chart_hides_archived_nodes_and_their_parent_references() {
    let f = fixture().await;
    let archived = f.home.path().join("agents/finance/agent.toml");
    let content = std::fs::read_to_string(&archived).unwrap().replace("status = \"active\"", "status = \"archived\"");
    std::fs::write(archived, content).unwrap();
    let child = f.home.path().join("agents/sales/agent.toml");
    let content = std::fs::read_to_string(&child).unwrap().replace("reports_to = \"\"", "reports_to = \"finance\"");
    std::fs::write(child, content).unwrap();
    let emp = person(&f.db, "org-reader", UserRole::Employee);
    let ctx = handshake_ctx(&emp, UserRole::Employee, &[]);
    f.db.bind_agent(&emp, "sales", AccessLevel::Viewer).unwrap();
    f.db.bind_agent(&emp, "finance", AccessLevel::Viewer).unwrap();
    let frame = f.handler.handle("agents.org_chart", json!({ "include_archived": true }), &ctx).await;
    assert_eq!(listed_agents(&frame), vec!["sales"]);
    let payload = ok_payload(&frame);
    let sales = payload["agents"].as_array().unwrap().iter().find(|a| a["name"] == "sales").unwrap();
    assert_eq!(sales["reports_to"], "");
}

#[tokio::test]
async fn org_chart_refuses_suspended_account_on_existing_connection() {
    let f = fixture().await;
    let emp = person(&f.db, "org-reader", UserRole::Employee);
    let ctx = handshake_ctx(&emp, UserRole::Employee, &[]);
    ok_payload(&f.handler.handle("agents.org_chart", json!({}), &ctx).await);
    f.db.set_user_status(&emp, duduclaw_auth::UserStatus::Suspended).unwrap();
    assert_eq!(error_of(&f.handler.handle("agents.org_chart", json!({}), &ctx).await),
        json!("account is suspended or offboarded"));
}

#[tokio::test]
async fn org_chart_unreadable_registry_refuses_stale_structure() {
    let f = fixture().await;
    let emp = person(&f.db, "org-reader", UserRole::Employee);
    let ctx = handshake_ctx(&emp, UserRole::Employee, &[]);
    ok_payload(&f.handler.handle("agents.org_chart", json!({}), &ctx).await);
    std::fs::rename(f.home.path().join("agents"), f.home.path().join("unavailable-agents")).unwrap();
    let frame = f.handler.handle("agents.org_chart", json!({}), &ctx).await;
    assert!(matches!(frame, WsFrame::Response { ok: false, .. }), "{frame:?}");
}

#[tokio::test]
async fn unbinding_reaches_an_open_connection_on_the_next_rpc() {
    let f = fixture().await;
    let emp = person(&f.db, "emp", UserRole::Employee);
    f.db.bind_agent(&emp, "sales", AccessLevel::Owner).unwrap();
    f.db.bind_agent(&emp, "hr", AccessLevel::Owner).unwrap();
    let ctx = handshake_ctx(&emp, UserRole::Employee, &[("sales", AccessLevel::Owner), ("hr", AccessLevel::Owner)]);

    let before = f.handler.handle("agents.list", json!({}), &ctx).await;
    assert_eq!(listed_agents(&before), vec!["hr", "sales"]);

    f.db.unbind_agent(&emp, "hr").unwrap();
    // Same connection, same handshake context, no re-login.
    let after = f.handler.handle("agents.list", json!({}), &ctx).await;
    assert_eq!(listed_agents(&after), vec!["sales"]);
    let denied = f
        .handler
        .handle("agents.avatar", json!({"agent_id": "hr"}), &ctx)
        .await;
    assert!(matches!(denied, WsFrame::Response { ok: false, .. }), "{denied:?}");
}

#[tokio::test]
async fn demotion_and_suspension_apply_without_relogin() {
    let f = fixture().await;
    let boss = person(&f.db, "boss", UserRole::Admin);
    let ctx = handshake_ctx(&boss, UserRole::Admin, &[]);
    ok_payload(&f.handler.handle("users.list", json!({}), &ctx).await);

    f.db.update_user(&boss, None, Some(UserRole::Employee), None).unwrap();
    let demoted = f.handler.handle("users.list", json!({}), &ctx).await;
    assert_eq!(error_of(&demoted), json!("permission denied"));

    f.db.set_user_status(&boss, duduclaw_auth::UserStatus::Suspended).unwrap();
    let suspended = f.handler.handle("agents.list", json!({}), &ctx).await;
    assert_eq!(error_of(&suspended), json!("account is suspended or offboarded"));
}

#[tokio::test]
async fn stale_claims_never_widen_and_unknown_users_are_refused() {
    let f = fixture().await;
    let emp = person(&f.db, "emp", UserRole::Employee);
    // The token claims Admin and a finance binding; the database says neither.
    let forged = handshake_ctx(&emp, UserRole::Admin, &[("finance", AccessLevel::Owner)]);
    assert_eq!(
        error_of(&f.handler.handle("users.list", json!({}), &forged).await),
        json!("permission denied")
    );
    assert!(listed_agents(&f.handler.handle("agents.list", json!({}), &forged).await).is_empty());

    let ghost = handshake_ctx("deleted-user", UserRole::Admin, &[]);
    assert_eq!(
        error_of(&f.handler.handle("agents.list", json!({}), &ghost).await),
        json!("account is suspended or offboarded")
    );
}

#[tokio::test]
async fn a_database_read_error_refuses_the_call_and_is_counted() {
    let f = fixture().await;
    let boss = person(&f.db, "boss", UserRole::Admin);
    f.db.bind_agent(&boss, "sales", AccessLevel::Owner).unwrap();
    let ctx = handshake_ctx(&boss, UserRole::Admin, &[("sales", AccessLevel::Owner)]);
    ok_payload(&f.handler.handle("users.list", json!({}), &ctx).await);
    let (failures_before, _) = crate::handlers::live_context::read_failure_stats();

    // Break the bindings table behind the gateway's back.
    let raw = rusqlite::Connection::open(f.home.path().join("users.db")).unwrap();
    raw.execute_batch("DROP TABLE user_agent_bindings").unwrap();
    raw.execute(
        "UPDATE auth_meta SET value = value + 1 WHERE key = 'acl_generation'",
        [],
    )
    .unwrap();
    drop(raw);

    // Nothing from the token is reused: not the role, not the bindings, and
    // not even the self-service allowlist (the store cannot prove the
    // forced-password-change flag is clear).
    for method in ["users.list", "agents.list", "users.me", "ping"] {
        assert_eq!(
            error_of(&f.handler.handle(method, json!({}), &ctx).await),
            json!("authentication service unavailable"),
            "{method}"
        );
    }
    let (failures_after, last) = crate::handlers::live_context::read_failure_stats();
    assert!(failures_after >= failures_before + 4, "{failures_before} → {failures_after}");
    assert!(last > 0);
}

#[tokio::test]
async fn the_forced_password_change_flag_is_live() {
    let f = fixture().await;
    let pw = f.db.ensure_default_admin().unwrap().expect("bootstrap admin");
    let owner = f.db.get_bootstrap_owner().unwrap().unwrap();
    let issued = crate::auth_config::issue_test_api_session(&f.db, &f.jwt, &owner, &[]).unwrap();
    let claims = f.jwt.verify_access_token(&issued.access_token).unwrap();
    let ctx = UserContext::from_claims(&claims, true).unwrap();
    let blocked = f.handler.handle("agents.list", json!({}), &ctx).await;
    assert_eq!(error_of(&blocked)["code"], MUST_CHANGE_PASSWORD_ERROR_CODE);

    let changed = crate::auth_config::with_test_dashboard_claims(
        &claims,
        f.handler.handle(
            "users.change_password",
            json!({"current_password": pw, "new_password": "a-Str0ng-New-Passw0rd!"}),
            &ctx,
        ),
    ).await;
    let payload = ok_payload(&changed);
    let replacement = f.jwt.verify_access_token(payload["access_token"].as_str().unwrap()).unwrap();
    assert_ne!(replacement.jti, claims.jti);
    assert_eq!(replacement.credential_epoch, claims.credential_epoch + 1);
    assert!(!f.db.remember_session_valid_for_token(
        claims.jti.as_deref(), &owner.id, Some(claims.iat), chrono::Utc::now().timestamp(),
    ).unwrap());
    // Even with stale flag metadata, the replacement sees the live unlock.
    let ctx = UserContext::from_claims(&replacement, true).unwrap();
    ok_payload(&f.handler.handle("agents.list", json!({}), &ctx).await);

    // The other direction: a context that thinks it is clear, for an account
    // the database still flags, stays restricted.
    let f2 = fixture().await;
    f2.db.ensure_default_admin().unwrap().expect("bootstrap admin");
    let owner2 = f2.db.get_bootstrap_owner().unwrap().unwrap();
    let clear = handshake_ctx(&owner2.id, UserRole::Admin, &[]);
    let still = f2.handler.handle("agents.list", json!({}), &clear).await;
    assert_eq!(error_of(&still)["code"], MUST_CHANGE_PASSWORD_ERROR_CODE);
}

#[tokio::test]
async fn system_and_unwired_handlers_keep_the_passed_context() {
    let f = fixture().await;
    person(&f.db, "someone", UserRole::Employee);
    let system = UserContext::admin_fallback();
    ok_payload(&f.handler.handle("users.list", json!({}), &system).await);

    // No user database wired in: nothing to refresh from (no JWT session can
    // exist without one).
    let home = tempfile::tempdir().unwrap();
    seed_agent(home.path(), "sales");
    let bare = MethodHandler::new(home.path().to_path_buf()).await;
    let emp = handshake_ctx("emp", UserRole::Employee, &[("sales", AccessLevel::Owner)]);
    assert_eq!(listed_agents(&bare.handle("agents.list", json!({}), &emp).await), vec!["sales"]);
}

#[test]
fn the_cache_is_keyed_by_generation() {
    let home = tempfile::tempdir().unwrap();
    let db = UserDb::new(&home.path().join("users.db")).unwrap();
    let emp = person(&db, "emp", UserRole::Employee);
    db.bind_agent(&emp, "sales", AccessLevel::Owner).unwrap();
    let cache = LiveContextCache::default();
    let jwt = handshake_ctx(&emp, UserRole::Employee, &[]);

    let first = resolve_live_context(&db, &cache, &jwt).unwrap();
    assert!(first.agent_access.contains_key("sales"));
    assert_eq!(cache.len(), 1);

    // A write that bypasses UserDb (and so the bump) is not seen: proves the
    // cached entry is what answered.
    let raw = rusqlite::Connection::open(home.path().join("users.db")).unwrap();
    raw.execute("DELETE FROM user_agent_bindings", []).unwrap();
    let cached = resolve_live_context(&db, &cache, &jwt).unwrap();
    assert!(cached.agent_access.contains_key("sales"));

    // Any UserDb write bumps the generation and the next call re-reads.
    db.bind_agent(&emp, "hr", AccessLevel::Viewer).unwrap();
    let fresh = resolve_live_context(&db, &cache, &jwt).unwrap();
    assert_eq!(fresh.agent_access.keys().collect::<Vec<_>>(), vec!["hr"]);
    assert_eq!(fresh.acl_generation, db.acl_generation().unwrap());

    // An unreadable generation bypasses the cache instead of trusting it,
    // and the read failure that follows refuses.
    raw.execute("DELETE FROM auth_meta", []).unwrap();
    assert_eq!(
        resolve_live_context(&db, &cache, &jwt).unwrap_err(),
        "authentication service unavailable"
    );
}

#[test]
fn team_grants_reach_the_live_context_but_not_agent_access() {
    let home = tempfile::tempdir().unwrap();
    let db = UserDb::new(&home.path().join("users.db")).unwrap();
    let mgr = person(&db, "mgr", UserRole::Manager);
    let emp = person(&db, "emp", UserRole::Employee);
    db.set_manager(&emp, Some(&mgr)).unwrap();
    db.bind_agent(&emp, "sales", AccessLevel::Owner).unwrap();
    let live = resolve_live_context(&db, &LiveContextCache::default(), &handshake_ctx(&mgr, UserRole::Manager, &[]))
        .unwrap();
    assert!(live.can_call_agent("sales") && live.can_assign_to("sales"));
    assert!(!live.has_agent_access("sales", AccessLevel::Viewer), "memory/settings RPCs stay direct-only");
    assert!(live.visible_agents().unwrap().is_empty(), "agents.list stays direct-only in this release");
}

// ── users.* manager_user_id ──────────────────────────────────────────

#[tokio::test]
async fn users_rpcs_set_clear_and_list_the_manager() {
    let f = fixture().await;
    let admin_id = person(&f.db, "admin", UserRole::Admin);
    let admin = handshake_ctx(&admin_id, UserRole::Admin, &[]);
    let mgr = person(&f.db, "mgr", UserRole::Manager);

    let created = ok_payload(
        &f.handler
            .handle(
                "users.create",
                json!({"email": "lead@test.invalid", "display_name": "lead", "password": "lead-password-1",
                       "role": "manager", "manager_user_id": mgr}),
                &admin,
            )
            .await,
    );
    let lead = created["user"]["id"].as_str().unwrap().to_string();
    assert_eq!(created["user"]["manager_user_id"], json!(mgr));

    let emp1 = person(&f.db, "emp1", UserRole::Employee);
    ok_payload(&f.handler.handle("users.update", json!({"user_id": emp1, "manager_user_id": lead}), &admin).await);

    let list = ok_payload(&f.handler.handle("users.list", json!({}), &admin).await);
    let manager_of = |id: &str| {
        list["users"].as_array().unwrap().iter().find(|u| u["id"] == id).unwrap()["manager_user_id"].clone()
    };
    assert_eq!(manager_of(&lead), json!(mgr));
    assert_eq!(manager_of(&emp1), json!(lead));
    assert_eq!(manager_of(&mgr), Value::Null);

    // Absent key leaves it; "" and null clear it.
    ok_payload(&f.handler.handle("users.update", json!({"user_id": emp1, "display_name": "Emp 1"}), &admin).await);
    assert_eq!(f.db.get_user(&emp1).unwrap().unwrap().manager_user_id, Some(lead.clone()));
    ok_payload(&f.handler.handle("users.update", json!({"user_id": emp1, "manager_user_id": ""}), &admin).await);
    assert_eq!(f.db.get_user(&emp1).unwrap().unwrap().manager_user_id, None);
    ok_payload(&f.handler.handle("users.update", json!({"user_id": emp1, "manager_user_id": lead}), &admin).await);
    ok_payload(&f.handler.handle("users.update", json!({"user_id": emp1, "manager_user_id": null}), &admin).await);
    assert_eq!(f.db.get_user(&emp1).unwrap().unwrap().manager_user_id, None);

    let audit = f.db.query_audit_log(Some(&admin_id), Some("user.set_manager"), 20).unwrap();
    assert!(audit.len() >= 4, "{audit:?}");
}

#[tokio::test]
async fn users_rpcs_return_coded_manager_errors() {
    let f = fixture().await;
    let admin = handshake_ctx(&person(&f.db, "admin", UserRole::Admin), UserRole::Admin, &[]);
    let mgr = person(&f.db, "mgr", UserRole::Manager);
    let lead = person(&f.db, "lead", UserRole::Manager);
    let emp1 = person(&f.db, "emp1", UserRole::Employee);
    f.db.set_manager(&lead, Some(&mgr)).unwrap();
    f.db.set_manager(&emp1, Some(&lead)).unwrap();

    let code = |frame: WsFrame| error_of(&frame)["code"].clone();
    // mgr under lead closes a loop.
    assert_eq!(
        code(f.handler.handle("users.update", json!({"user_id": mgr, "manager_user_id": lead}), &admin).await),
        json!("manager_cycle")
    );
    assert_eq!(
        code(f.handler.handle("users.update", json!({"user_id": mgr, "manager_user_id": mgr}), &admin).await),
        json!("manager_cycle")
    );
    // Below lead, but an Employee: the role check answers first.
    assert_eq!(
        code(f.handler.handle("users.update", json!({"user_id": lead, "manager_user_id": emp1}), &admin).await),
        json!("manager_role")
    );
    let emp2 = person(&f.db, "emp2", UserRole::Employee);
    assert_eq!(
        code(f.handler.handle("users.update", json!({"user_id": emp2, "manager_user_id": emp1}), &admin).await),
        json!("manager_role")
    );
    assert_eq!(
        code(
            f.handler
                .handle(
                    "users.create",
                    json!({"email": "x@test.invalid", "display_name": "x", "password": "x-password-1",
                           "manager_user_id": emp1}),
                    &admin,
                )
                .await
        ),
        json!("manager_role")
    );
    assert!(f.db.get_user_by_email("x@test.invalid").unwrap().is_none(), "no half-created account");

    // A refused manager in a request that also renames: nothing applies.
    let refused = f
        .handler
        .handle("users.update", json!({"user_id": mgr, "display_name": "renamed", "manager_user_id": lead}), &admin)
        .await;
    assert_eq!(error_of(&refused)["code"], json!("manager_cycle"));
    assert_eq!(f.db.get_user(&mgr).unwrap().unwrap().display_name, "mgr");

    // Demotion with a direct report: refused, and nothing else in the
    // request applies.
    let refused = f
        .handler
        .handle("users.update", json!({"user_id": lead, "role": "employee", "display_name": "renamed"}), &admin)
        .await;
    assert_eq!(error_of(&refused)["code"], json!("manager_has_reports"));
    let lead_row = f.db.get_user(&lead).unwrap().unwrap();
    assert_eq!((lead_row.role, lead_row.display_name.as_str()), (UserRole::Manager, "lead"));

    // Too deep: an eight-person chain cannot take a ninth below it.
    let mut above = mgr.clone();
    for i in 0..7 {
        let next = person(&f.db, &format!("c{i}"), UserRole::Manager);
        f.db.set_manager(&next, Some(&above)).unwrap();
        above = next;
    }
    assert_eq!(
        code(f.handler.handle("users.update", json!({"user_id": emp2, "manager_user_id": above}), &admin).await),
        json!("manager_too_deep")
    );
}

#[tokio::test]
async fn offboard_reparents_and_reports_it() {
    let f = fixture().await;
    let admin_id = person(&f.db, "admin", UserRole::Admin);
    let admin = handshake_ctx(&admin_id, UserRole::Admin, &[]);
    let mgr = person(&f.db, "mgr", UserRole::Manager);
    let lead = person(&f.db, "lead", UserRole::Manager);
    let emp1 = person(&f.db, "emp1", UserRole::Employee);
    f.db.set_manager(&lead, Some(&mgr)).unwrap();
    f.db.set_manager(&emp1, Some(&lead)).unwrap();
    f.db.bind_agent(&lead, "sales", AccessLevel::Owner).unwrap();

    let out = ok_payload(&f.handler.handle("users.offboard", json!({"user_id": lead}), &admin).await);
    assert_eq!(out["reparented"], json!([{"user_id": emp1, "manager_user_id": mgr}]));
    assert_eq!(out["transferred_agents"], json!([]));
    assert_eq!(f.db.get_user(&emp1).unwrap().unwrap().manager_user_id, Some(mgr.clone()));
    assert_eq!(f.db.query_audit_log(Some(&admin_id), Some("user.reparent"), 5).unwrap().len(), 1);

    // With transfer_to: an Employee target cannot take reports.
    let emp2 = person(&f.db, "emp2", UserRole::Employee);
    let refused = f
        .handler
        .handle("users.offboard", json!({"user_id": mgr, "transfer_to": emp2}), &admin)
        .await;
    assert_eq!(error_of(&refused)["code"], json!("manager_role"));
    assert_eq!(f.db.get_user(&mgr).unwrap().unwrap().status, duduclaw_auth::UserStatus::Active);

    let heir = person(&f.db, "heir", UserRole::Manager);
    let out = ok_payload(&f.handler.handle("users.offboard", json!({"user_id": mgr, "transfer_to": heir}), &admin).await);
    assert_eq!(out["reparented"], json!([{"user_id": emp1, "manager_user_id": heir}]));
}

#[tokio::test]
async fn manager_fields_stay_behind_the_edition_gate() {
    let f = fixture().await;
    f.handler
        .set_edition_override(Some(duduclaw_core::EditionProfile::Personal))
        .await;
    let admin = handshake_ctx(&person(&f.db, "admin", UserRole::Admin), UserRole::Admin, &[]);
    let emp = person(&f.db, "emp", UserRole::Employee);
    let frame = f
        .handler
        .handle("users.update", json!({"user_id": emp, "manager_user_id": "x"}), &admin)
        .await;
    assert_eq!(error_of(&frame)["code"], json!(ENTERPRISE_ONLY_ERROR_CODE));
    // agents.list is not edition-gated and still answers (live) in Personal.
    ok_payload(&f.handler.handle("agents.list", json!({}), &admin).await);
}

// ── latency (H1): run with `--ignored --nocapture` ──────────────────

fn percentile(sorted: &[std::time::Duration], p: f64) -> std::time::Duration {
    let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[idx]
}

/// N cheap RPCs (`ping`, which still pays the live identity read) on a
/// two-worker runtime while two logins hash passwords in a loop. `inline`
/// reproduces the old login handler (argon2 on a runtime worker); the other
/// mode is the current one (blocking pool). Prints p50 / p95 / max.
async fn rpc_latency_under_logins(mode: &str, rpcs: usize) -> (std::time::Duration, std::time::Duration, std::time::Duration) {
    let f = fixture().await;
    let emp = person(&f.db, "emp", UserRole::Employee);
    f.db.bind_agent(&emp, "sales", AccessLevel::Owner).unwrap();
    let ctx = handshake_ctx(&emp, UserRole::Employee, &[]);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut logins = Vec::new();
    if mode != "none" {
        for _ in 0..2 {
            let db = f.db.clone();
            let stop = stop.clone();
            let inline = mode == "inline";
            logins.push(tokio::spawn(async move {
                let mut n = 0u32;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    if inline {
                        let _ = db.verify_password("emp@test.invalid", "isolated-test-password");
                    } else {
                        let db = db.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            db.verify_password("emp@test.invalid", "isolated-test-password")
                        })
                        .await;
                    }
                    n += 1;
                    tokio::task::yield_now().await;
                }
                n
            }));
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    // The RPC loop runs as a spawned task, i.e. on the same two runtime
    // workers the login tasks use, and paces itself so the run overlaps many
    // password hashes. Every 10th call follows a binding change, so it pays
    // the full live rebuild instead of a cache hit.
    let handler = Arc::new(f.handler);
    let rpc_task = {
        let handler = handler.clone();
        let db = f.db.clone();
        let emp = emp.clone();
        tokio::spawn(async move {
            let mut samples = Vec::with_capacity(rpcs);
            for i in 0..rpcs {
                if i % 10 == 0 {
                    let db = db.clone();
                    let emp = emp.clone();
                    tokio::task::spawn_blocking(move || db.bind_agent(&emp, "hr", AccessLevel::Viewer))
                        .await
                        .unwrap()
                        .unwrap();
                }
                let t = std::time::Instant::now();
                let frame = handler.handle("ping", json!({}), &ctx).await;
                samples.push(t.elapsed());
                ok_payload(&frame);
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            }
            samples
        })
    };
    let mut samples = rpc_task.await.unwrap();
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let mut hashed = 0;
    for l in logins {
        hashed += l.await.unwrap();
    }
    samples.sort();
    let (p50, p95, max) = (percentile(&samples, 0.5), percentile(&samples, 0.95), *samples.last().unwrap());
    println!("mode={mode:<8} rpcs={rpcs} logins_hashed={hashed} p50={p50:?} p95={p95:?} max={max:?}");
    (p50, p95, max)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "latency measurement; run explicitly"]
async fn live_acl_latency_with_two_concurrent_logins() {
    let n = 300;
    rpc_latency_under_logins("none", n).await;
    let (_, p95, _) = rpc_latency_under_logins("blocking", n).await;
    rpc_latency_under_logins("inline", n).await;
    assert!(p95 < std::time::Duration::from_millis(250), "p95 {p95:?} with logins on the blocking pool");
}

#[tokio::test]
async fn employee_lists_only_bound_agents_and_binding_defaults_to_operator() {
    let f = fixture().await;
    let admin = handshake_ctx(&person(&f.db, "admin", UserRole::Admin), UserRole::Admin, &[]);
    let emp = person(&f.db, "emp", UserRole::Employee);
    let ctx = handshake_ctx(&emp, UserRole::Employee, &[]);
    ok_payload(&f.handler.handle("users.bind_agent", json!({"user_id": emp, "agent_name": "sales"}), &admin).await);
    assert_eq!(f.db.check_agent_access(&emp, "sales").unwrap(), Some(AccessLevel::Operator));
    assert_eq!(listed_agents(&f.handler.handle("agents.list", json!({}), &ctx).await), vec!["sales"]);
    assert!(matches!(f.handler.handle("users.bind_agent", json!({"user_id": emp, "agent_name": ""}), &admin).await,
        WsFrame::Response { ok: false, .. }));
    assert_eq!(f.db.get_user_agents(&emp).unwrap().len(), 1);
}

#[tokio::test]
async fn company_aggregates_and_expensive_actions_refuse_employees() {
    let f = fixture().await;
    let emp = person(&f.db, "emp", UserRole::Employee);
    // Even Owner bindings do not grant a company-wide role.
    f.db.bind_agent(&emp, "sales", AccessLevel::Owner).unwrap();
    let ctx = handshake_ctx(&emp, UserRole::Employee, &[]);
    for method in ["billing.usage", "growth.daily_report", "widgets.custom.generate", "models.refresh"] {
        assert_eq!(error_of(&f.handler.handle(method, json!({}), &ctx).await), json!("permission denied"), "{method}");
    }
}

#[tokio::test]
async fn managers_monitor_live_team_grants_without_content_or_write_access() {
    let f = fixture().await;
    let manager = person(&f.db, "mgr", UserRole::Manager);
    let report = person(&f.db, "report", UserRole::Employee);
    f.db.set_manager(&report, Some(&manager)).unwrap();
    f.db.bind_agent(&report, "sales", AccessLevel::Owner).unwrap();
    f.db.bind_agent(&report, "hr", AccessLevel::Viewer).unwrap();
    let ctx = handshake_ctx(&manager, UserRole::Manager, &[]);
    f.handler.set_task_store(Arc::new(TaskStore::open(f.home.path()).unwrap())).await;
    let sessions = crate::session::SessionManager::new(&f.home.path().join("sessions.db")).unwrap();
    let private_session = "telegram:private-contact-123";
    sessions.get_or_create(private_session, "sales").await.unwrap();
    sessions.append_message(private_session, "user", "PRIVATE PROMPT", 1).await.unwrap();
    sessions.append_message(private_session, "assistant", "PRIVATE ANSWER", 1).await.unwrap();

    // agents.list remains direct-only; callable grants are capped at Operator.
    assert!(listed_agents(&f.handler.handle("agents.list", json!({}), &ctx).await).is_empty());
    let live = resolve_live_context(&f.db, &LiveContextCache::default(), &ctx).unwrap();
    assert_eq!(live.team_access["sales"].level, AccessLevel::Operator);
    assert!(!live.has_agent_access("sales", AccessLevel::Viewer));
    for agent in ["sales", "hr"] {
        ok_payload(&f.handler.handle("timeline.list", json!({"agent_id": agent}), &ctx).await);
        ok_payload(&f.handler.handle("runs.list", json!({"agent_id": agent}), &ctx).await);
    }
    let runs = ok_payload(&f.handler.handle("runs.list", json!({"agent_id": "sales"}), &ctx).await);
    let run = &runs["runs"][0];
    assert_eq!(run["read_only"], true);
    let serialized = runs.to_string();
    for secret in [private_session, "PRIVATE PROMPT", "PRIVATE ANSWER"] {
        assert!(!serialized.contains(secret), "{serialized}");
    }
    let detail = ok_payload(&f.handler.handle("runs.get", json!({"run_id": run["id"]}), &ctx).await);
    assert_eq!(detail["events"], json!([]));
    assert_eq!(detail["read_only"], true);
    for (method, params) in [
        ("agents.pause", json!({"agent_id": "sales"})),
        ("agents.update", json!({"agent_id": "sales", "display_name": "changed"})),
        ("memory.search", json!({"agent_id": "sales", "query": "secret"})),
        ("decisions.dismiss", json!({"agent_id": "sales", "decision_id": "x"})),
        ("activity.list", json!({"agent_id": "sales"})),
    ] {
        assert!(matches!(f.handler.handle(method, params, &ctx).await, WsFrame::Response { ok: false, .. }), "{method}");
    }
    assert!(matches!(f.handler.handle("runs.list", json!({"agent_id": "finance"}), &ctx).await, WsFrame::Response { ok: false, .. }));
    assert!(matches!(f.handler.handle("timeline.list", json!({}), &ctx).await, WsFrame::Response { ok: false, .. }));
    f.db.unbind_agent(&report, "sales").unwrap();
    for method in ["runs.list", "timeline.list"] {
        assert!(matches!(f.handler.handle(method, json!({"agent_id": "sales"}), &ctx).await, WsFrame::Response { ok: false, .. }), "{method}");
    }
    assert!(matches!(f.handler.handle("runs.get", json!({"run_id": run["id"]}), &ctx).await, WsFrame::Response { ok: false, .. }));
}

#[tokio::test]
async fn preset_change_reaches_cached_connection_without_generation_change() {
    let f = fixture().await;
    let emp = person(&f.db, "preset-reader", UserRole::Employee);
    f.db.bind_agent(&emp, "sales", AccessLevel::Owner).unwrap();
    f.db.bind_agent(&emp, "hr", AccessLevel::Owner).unwrap();
    let ctx = handshake_ctx(&emp, UserRole::Employee, &[("sales", AccessLevel::Owner), ("hr", AccessLevel::Owner)]);
    let params = json!({"agent_id":"sales"});
    ok_payload(&f.handler.handle("agents.inspect", params.clone(), &ctx).await);
    assert!(f.handler.live_context(&ctx).await.unwrap().agent_access.contains_key("sales"));
    let generation = f.db.acl_generation().unwrap();
    duduclaw_core::preset::install_system_operator_preset(f.home.path(), false).unwrap();
    crate::model_tier::save::bindings::fixture_bind(f.home.path(), "sales", &f.home.path().join("agents/sales"),
        "system-operator", "test", "test").unwrap();
    assert_eq!(f.db.acl_generation().unwrap(), generation);
    let live = f.handler.live_context(&ctx).await.unwrap();
    assert!(!live.agent_access.contains_key("sales"));
    assert!(live.agent_access.contains_key("hr"));
    assert_eq!(error_of(&f.handler.handle("agents.inspect", params.clone(), &ctx).await), json!("permission denied"));
    ok_payload(&f.handler.handle("agents.inspect", json!({"agent_id":"hr"}), &ctx).await);
    ok_payload(&f.handler.handle("agents.inspect", params, &UserContext::admin_fallback()).await);
    // The cache retains raw authority, so unbinding the preset restores the
    // existing grant at the same generation, without touching users.db.
    std::fs::write(duduclaw_core::preset::bindings_path(f.home.path()), "schema = 1\n").unwrap();
    assert!(f.handler.live_context(&ctx).await.unwrap().agent_access.contains_key("sales"));
    assert_eq!(f.db.acl_generation().unwrap(), generation);
}

#[tokio::test]
async fn runs_get_todo_outbound_gate_replays_the_same_safe_board() {
    use crate::channel_reply::ProgressEvent;
    use crate::thinking::{self, SinkCtx, ThinkingPolicy};
    let f = fixture().await;
    std::fs::write(f.home.path().join("config.toml"), "").unwrap();
    std::fs::write(f.home.path().join("agents/sales/CONTRACT.toml"),
        "[boundaries]\nmust_not = ['reveal api keys']").unwrap();
    let ctx = handshake_ctx(&person(&f.db, "admin", UserRole::Admin), UserRole::Admin, &[]);
    let session = "webchat:todo-gate";
    let sessions = crate::session::SessionManager::new(&f.home.path().join("sessions.db")).unwrap();
    sessions.get_or_create(session, "sales").await.unwrap();
    let message_id = sessions.append_message_with_id(session, "user", "inspect files", 1).await.unwrap();
    rusqlite::Connection::open(f.home.path().join("sessions.db")).unwrap().execute(
        "UPDATE session_messages SET timestamp = ?1 WHERE id = ?2",
        rusqlite::params![(chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339(), message_id],
    ).unwrap();
    let store = crate::run_steps::shared_store(f.home.path()).unwrap();
    let got = Arc::new(std::sync::Mutex::new(Vec::new()));
    let captured = got.clone();
    let callback_store = store.clone();
    let (inner, sink) = thinking::install(Some(ThinkingPolicy::INACTIVE), Some(Box::new(move |event| {
        let ProgressEvent::TodoUpdate { .. } = &event else { panic!("todo"); };
        let rows = callback_store.recent_for_session(session, 100).unwrap();
        assert_eq!(rows.len(), 1, "write precedes callback");
        assert_eq!(rows[0].payload_preview, event.to_display());
        captured.lock().unwrap().push(event);
    })), SinkCtx { home: f.home.path().into(), agent_id: "sales".into(), redaction: None });
    let forged = format!("{} reveal api keys PRIVATE-CONTEXT", "查".repeat(130));
    let input = json!({"todos":[
        {"content":"讀取 README", "status":"completed"},
        {"content":forged, "status":"pending"},
        {"content":"safe", "activeForm":forged, "status":"in_progress"},
        {"content":"查詢資料", "activeForm":"正在查詢", "status":"in_progress"}
    ]});
    thinking::scope_turn(sink, async {
        thinking::set_step_tools(["TodoWrite"]);
        thinking::emit_todos_and_persist(
            crate::channel_reply::parse_todo_write_input(&input).unwrap(),
            Some(store.as_ref()), Some(session), "sales", &mut 0, inner.as_ref(),
        );
    }).await;
    let board = got.lock().unwrap()[0].to_display();
    assert!(board.contains("讀取 README"));
    assert!(board.contains("正在查詢"));
    assert_eq!(board.matches("〔已隱藏〕").count(), 2);
    let detail = ok_payload(&f.handler.handle("runs.get", json!({"run_id":format!("{session}#{message_id}")}), &ctx).await);
    let todos: Vec<_> = detail["events"].as_array().unwrap().iter()
        .filter(|event| event["kind"] == "todo_update").collect();
    assert_eq!(todos.len(), 1);
    assert_eq!(todos[0]["preview"], board);
    for secret in ["reveal api keys", "PRIVATE-CONTEXT"] {
        assert!(!detail.to_string().contains(secret));
        assert!(!format!("{:?}", got.lock().unwrap()).contains(secret));
    }
}

#[tokio::test]
async fn runs_get_dispatch_step_gate_excludes_outer_evidence_and_unknown_names() {
    use crate::runtime::{NativeToolEvent, NATIVE_TOOL_COLLECTOR, extend_native_tool_events};
    let f = fixture().await;
    let ctx = handshake_ctx(&person(&f.db, "admin", UserRole::Admin), UserRole::Admin, &[]);
    let event = |name: &str, success| NativeToolEvent {
        tool_name: name.into(), success, input_text: Some("PRIVATE-ARGS".into()), result_text: None,
    };
    let collector = Arc::new(std::sync::Mutex::new(vec![event("OUTER-SECRET", true)]));
    NATIVE_TOOL_COLLECTOR.scope(collector.clone(), crate::claude_runner::invoke_recorded(
        f.home.path(), "sales", "inspect files", crate::cost_telemetry::RequestType::Dispatch,
        async {
            crate::thinking::set_step_tools(["Read"]);
            crate::thinking::note_dispatch_tool("Read");
            crate::thinking::note_dispatch_tool("FORGED-NAME");
            // A later widened request cannot authorize a previously unknown call.
            crate::thinking::set_step_tools(["FORGED-NAME"]);
            extend_native_tool_events(vec![event("Read", true), event("FORGED-NAME", false), event("UNOBSERVED", true)]);
            Ok(String::new())
        },
    )).await.unwrap();
    // Execution/grounding still receives the unmodified evidence.
    assert_eq!(collector.lock().unwrap()[2].tool_name, "FORGED-NAME");
    let store = crate::run_steps::shared_store(f.home.path()).unwrap();
    let runs = store.list_dispatch_runs("sales", 10).unwrap();
    assert_eq!(runs.len(), 1);
    let detail = ok_payload(&f.handler.handle("runs.get", json!({"run_id":format!("dispatch:{}", runs[0].id)}), &ctx).await);
    let steps: Vec<_> = detail["events"].as_array().unwrap().iter()
        .filter(|event| event["kind"] == "tool_step").collect();
    assert_eq!(steps.len(), 3);
    assert!(steps.iter().any(|step| step["label"] == "Read"));
    assert!(steps.iter().any(|step| step["label"] == "unknown ❌"));
    assert!(steps.iter().any(|step| step["label"] == "unknown"));
    assert!(steps.iter().all(|step| step["preview"] == ""));
    for secret in ["OUTER-SECRET", "FORGED-NAME", "UNOBSERVED", "PRIVATE-ARGS"] {
        assert!(!detail.to_string().contains(secret));
    }
}
