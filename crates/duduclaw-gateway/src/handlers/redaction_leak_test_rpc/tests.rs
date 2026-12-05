use super::*;
use sha2::{Digest, Sha256};

const SESSION: &str = "19500000-0000-4000-8000-000000000001";
const CSRF: [u8; 32] = [7; 32];
static RUN_TEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn fixture() -> (crate::fs_safe::GatewayTestHome, MethodHandler, Arc<UserDb>, UserContext) {
    let home = crate::fs_safe::gateway_test_home();
    let (handler, db, ctx) = fixture_in(home.path()).await;
    (home, handler, db, ctx)
}

async fn fixture_in(home: &std::path::Path) -> (MethodHandler, Arc<UserDb>, UserContext) {
    let db = Arc::new(UserDb::new(&home.join("users.db")).unwrap());
    let user = db.create_user("leak@test.invalid", "Admin", "test-password-123", UserRole::Admin).unwrap();
    let raw = rusqlite::Connection::open(home.join("users.db")).unwrap();
    raw.execute("INSERT INTO mfa_credentials(user_id,secret_enc,last_step) VALUES(?1,'test-only-unusable-secret',0)", [&user.id]).unwrap();
    let mut ctx = db.live_user_context(&user.id).unwrap().unwrap();
    ctx.origin = ContextOrigin::DashboardSession;
    let handler = MethodHandler::new(home.into()).await;
    handler.set_user_db(db.clone(), Arc::new(JwtConfig::new(b"leak-test-secret-1234567890123456"))).await;
    handler.set_test_edition(Some(duduclaw_core::EditionProfile::Enterprise)).await;
    raw.execute("INSERT INTO migration_dashboard_proofs(user_id,session_hash,epoch,verified_at,csrf)
        VALUES(?1,?2,?3,?4,?5)", rusqlite::params![ctx.user_id, format!("{:x}", Sha256::digest(SESSION.as_bytes())),
        ctx.credential_epoch, chrono::Utc::now().timestamp(), CSRF.as_slice()]).unwrap();
    (handler, db, ctx)
}

fn input() -> Value {
    json!({"agent":"hr-a","tool":"db_select","args":["source=test","table=customers"],
        "user_text":"PRIVATE-USER-TEXT","keep":false,"step_up_csrf":CSRF.to_vec()})
}
fn denied(frame: WsFrame) {
    assert!(matches!(frame, WsFrame::Response { ok: false, .. }), "{frame:?}");
}
async fn call(h: &MethodHandler, ctx: &UserContext, params: Value) -> WsFrame {
    crate::google_personal::DASHBOARD_SESSION.scope(Some((ctx.user_id.clone(), SESSION.into())),
        h.handle(METHOD, params, ctx)).await
}

#[tokio::test]
async fn redaction_leak_rpc_refuses_non_dashboard_and_non_admin() {
    let (home, h, db, ctx) = fixture().await;
    for origin in [ContextOrigin::Other, ContextOrigin::MemberKey, ContextOrigin::AdminToken] {
        let mut caller = ctx.clone(); caller.origin = origin;
        denied(call(&h, &caller, input()).await);
    }
    let mut member = ctx.clone(); member.member_key_id = Some("key".into());
    denied(call(&h, &member, input()).await);
    for role in [UserRole::Employee, UserRole::Manager] {
        let user = db.create_user(&format!("{role:?}@test.invalid"), "Member", "test-password-123", role).unwrap();
        let mut caller = db.live_user_context(&user.id).unwrap().unwrap();
        caller.origin = ContextOrigin::DashboardSession;
        denied(call(&h, &caller, input()).await);
    }
    // No verified JWT task-local, even with an otherwise valid Admin context.
    denied(h.handle_redaction_leak_test(METHOD, input(), &ctx).await);
    denied(h.handle_redaction_leak_test(METHOD, input(), &UserContext::admin_fallback()).await);
    assert!(!home.path().join("redaction").exists());
    assert!(!home.path().join("redaction-leak-summaries").exists());
}

#[tokio::test]
async fn redaction_leak_rpc_demoted_admin_refused_at_execution() {
    let (home, _, db, ctx) = fixture().await;
    let input: Input = serde_json::from_value(input()).unwrap();
    authorize_execution(home.path(), &db, &ctx, SESSION, &input).unwrap();
    let raw = rusqlite::Connection::open(home.path().join("users.db")).unwrap();
    raw.execute("UPDATE users SET role='employee' WHERE id=?1", [&ctx.user_id]).unwrap();
    // The queued job still holds the old Admin snapshot; the commit gate
    // must consult the current database before invoking the harness.
    assert!(execute(home.path(), &db, &ctx, SESSION, &input, None).await.is_err());
    assert!(db.query_audit_log(Some(&ctx.user_id), Some("redaction.leak_test.requested"), 10).unwrap().is_empty());
    assert!(!home.path().join("redaction").exists());
}

#[tokio::test]
async fn redaction_leak_rpc_requires_fresh_matching_step_up() {
    let (home, h, db, ctx) = fixture().await;
    let mut params = input(); params.as_object_mut().unwrap().remove("step_up_csrf");
    denied(call(&h, &ctx, params).await);
    let mut params = input(); params["step_up_csrf"] = json!(([8u8; 32].to_vec()));
    denied(call(&h, &ctx, params).await);
    let parsed: Input = serde_json::from_value(input()).unwrap();
    assert!(authorize_execution(home.path(), &db, &ctx, "19500000-0000-4000-8000-000000000002", &parsed).is_err());
    let raw = rusqlite::Connection::open(home.path().join("users.db")).unwrap();
    raw.execute("UPDATE migration_dashboard_proofs SET verified_at=0", []).unwrap();
    assert!(authorize_execution(home.path(), &db, &ctx, SESSION, &parsed).is_err());
}

#[tokio::test]
async fn redaction_leak_rpc_concurrent_run_refused_without_echoing_inputs() {
    let _serial = RUN_TEST.lock().await;
    let (_home, h, _, ctx) = fixture().await;
    let _running = RUN.acquire().await.unwrap();
    let frame = call(&h, &ctx, input()).await;
    let text = format!("{frame:?}");
    assert!(text.contains("already running"));
    for private in ["PRIVATE-USER-TEXT", "customers", "source=test"] { assert!(!text.contains(private)); }
    denied(frame);
}

#[tokio::test]
async fn redaction_leak_rpc_rejects_output_paths_unknown_methods_and_invalid_arguments() {
    let (_home, h, _, ctx) = fixture().await;
    for (key, value) in [("out", json!("/tmp/private")), ("tool", json!("Bash")),
        ("agent", json!("../outside")), ("args", json!(["duplicate=1","duplicate=2"]))] {
        let mut params = input(); params[key] = value;
        denied(call(&h, &ctx, params).await);
    }
    denied(h.handle_redaction_leak_test("redaction.leak_test.future", input(), &ctx).await);
    for method in [METHOD, "redaction.leak_test", "redaction.leak_test.future"] {
        assert!(owns(method));
        assert_eq!(super::super::dashboard_scope::minimum_role(method), Some(UserRole::Admin));
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn redaction_leak_rpc_success_and_keep_have_summary_only_audit_and_result() {
    let _serial = RUN_TEST.lock().await;
    let (home, _data, _) = harness::test_fixture();
    let (h, db, ctx) = fixture_in(home.path()).await;
    for keep in [false, true] {
        let mut params = input();
        params["keep"] = json!(keep);
        let frame = call(&h, &ctx, params).await;
        let WsFrame::Response { ok: true, payload: Some(summary), .. } = frame else {
            panic!("expected successful summary, got {frame:?}");
        };
        assert_eq!(summary["passed"], true);
        assert_eq!(summary["requests"], 2);
        assert_eq!(summary.as_object().unwrap().len(), 5);
        assert!(summary.as_object().unwrap().values().all(|v| v.is_boolean() || v.is_number()
            || v.as_object().is_some_and(|o| o.values().all(Value::is_boolean))));
        let rows = db.query_audit_log(Some(&ctx.user_id), Some(METHOD), 10).unwrap();
        let detail = rows.first().unwrap().detail.as_deref().unwrap();
        let audit: Value = serde_json::from_str(detail).unwrap();
        assert_eq!(audit, json!({"completed":true, "retained":keep, "summary":summary}));
        for private in ["PRIVATE-USER-TEXT", "fixture@example.invalid", "customers", "source=test", "step_up_csrf"] {
            assert!(!summary.to_string().contains(private));
            assert!(!detail.contains(private));
        }
        let directory = home.path().join("redaction-leak-summaries");
        if keep {
            let files: Vec<_> = std::fs::read_dir(directory).unwrap().collect();
            assert_eq!(files.len(), 1);
            let body = std::fs::read_to_string(files[0].as_ref().unwrap().path()).unwrap();
            assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), summary);
        } else {
            assert!(!directory.exists());
        }
    }
    assert_eq!(std::fs::read_to_string(home.path().join("redaction/vault.db")).unwrap(), "REAL-VAULT-MUST-NOT-OPEN");
    assert_eq!(std::fs::read_to_string(home.path().join("redaction/keys/original.key")).unwrap(), "REAL-KEY-MUST-NOT-READ");
    assert_eq!(db.query_audit_log(Some(&ctx.user_id), Some("redaction.leak_test.requested"), 10).unwrap().len(), 2);
}

#[tokio::test]
async fn redaction_leak_rpc_failed_setup_is_audited_without_sensitive_diagnostics() {
    let _serial = RUN_TEST.lock().await;
    let (home, h, db, ctx) = fixture().await;
    std::fs::write(home.path().join("config.toml"), "malformed PRIVATE-USER-TEXT config").unwrap();
    let mut params = input(); params["keep"] = json!(true);
    let frame = call(&h, &ctx, params).await;
    assert!(!format!("{frame:?}").contains("PRIVATE-USER-TEXT"));
    denied(frame);
    let rows = db.query_audit_log(Some(&ctx.user_id), Some(METHOD), 10).unwrap();
    let audit: Value = serde_json::from_str(rows[0].detail.as_deref().unwrap()).unwrap();
    assert_eq!(audit, json!({"completed":false, "retained":false, "summary":harness::Assertions::default().summary()}));
    assert!(!home.path().join("redaction-leak-summaries").exists());
    assert_eq!(RUN.available_permits(), 1);
}

#[tokio::test]
async fn redaction_leak_rpc_revoked_epoch_or_password_change_refused() {
    for mutation in ["credential_epoch=credential_epoch+1", "must_change_password=1", "status='suspended'"] {
        let (home, _, db, ctx) = fixture().await;
        let parsed: Input = serde_json::from_value(input()).unwrap();
        authorize_execution(home.path(), &db, &ctx, SESSION, &parsed).unwrap();
        let raw = rusqlite::Connection::open(home.path().join("users.db")).unwrap();
        raw.execute(&format!("UPDATE users SET {mutation} WHERE id=?1"), [&ctx.user_id]).unwrap();
        assert!(execute(home.path(), &db, &ctx, SESSION, &parsed, None).await.is_err());
        assert!(!home.path().join("redaction").exists());
    }
}

#[tokio::test]
async fn redaction_leak_rpc_personal_owner_is_live_and_never_break_glass() {
    let (home, _, db, ctx) = fixture().await;
    let parsed: Input = serde_json::from_value(input()).unwrap();
    let raw = rusqlite::Connection::open(home.path().join("users.db")).unwrap();
    // Shared employees are admitted before a Personal owner is recorded.
    authorize_execution(home.path(), &db, &ctx, SESSION, &parsed).unwrap();
    raw.execute("INSERT INTO isolation_personal_agents(agent_name,owner_user_id,created_at) VALUES('hr-a',?1,'now')",
        [&ctx.user_id]).unwrap();
    authorize_execution(home.path(), &db, &ctx, SESSION, &parsed).unwrap();
    assert!(execute(home.path(), &db, &ctx, SESSION, &parsed, None).await.is_err());
    crate::personal_visibility::with_break_glass_scope(async {
        // Populate the request cache deliberately; diagnostics must bypass it.
        assert_eq!(crate::personal_visibility::personal_owner(home.path(), "hr-a").unwrap(), Some(ctx.user_id.clone()));
        // Simulate a lifecycle owner change without invalidating either cache.
        raw.execute_batch("DROP TRIGGER isolation_personal_agents_no_update;
            UPDATE isolation_personal_agents SET owner_user_id='another-owner' WHERE agent_name='hr-a';").unwrap();
        crate::personal_visibility::record_break_glass(&ctx.user_id, "hr-a");
        assert!(authorize_execution(home.path(), &db, &ctx, SESSION, &parsed).is_err());
        assert!(execute(home.path(), &db, &ctx, SESSION, &parsed, Some(ctx.user_id.clone())).await.is_err());
    }).await;
    raw.execute_batch("UPDATE isolation_personal_agents SET owner_user_id='another-owner';
        DROP TABLE isolation_personal_agents;").unwrap();
    assert!(authorize_execution(home.path(), &db, &ctx, SESSION, &parsed).is_err());
    assert!(execute(home.path(), &db, &ctx, SESSION, &parsed, Some(ctx.user_id.clone())).await.is_err());
    assert!(!home.path().join("redaction-leak-summaries").exists());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn redaction_leak_rpc_owner_change_or_unreadable_mid_run_refuses_result() {
    for unreadable in [false, true] {
        let (home, _data, mut input) = harness::test_fixture();
        input.tool = "db_select".into();
        input.args = vec!["source=test".into(), "table=customers".into()];
        let (_, db, ctx) = fixture_in(home.path()).await;
        let raw = rusqlite::Connection::open(home.path().join("users.db")).unwrap();
        raw.execute("INSERT INTO isolation_personal_agents(agent_name,owner_user_id,created_at) VALUES('hr-a',?1,'now')",
            [&ctx.user_id]).unwrap();
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let authorized = || {
            if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 2 {
                let raw = rusqlite::Connection::open(home.path().join("users.db")).unwrap();
                if unreadable { raw.execute_batch("DROP TABLE isolation_personal_agents;").unwrap(); }
                else { raw.execute_batch("DROP TRIGGER isolation_personal_agents_no_update;
                    UPDATE isolation_personal_agents SET owner_user_id='new-owner';").unwrap(); }
            }
            authorize_execution(home.path(), &db, &ctx, SESSION, &input).is_ok()
        };
        assert!(harness::run(home.path(), &input, &authorized).await.is_err());
        assert!(calls.load(std::sync::atomic::Ordering::SeqCst) >= 3);
        assert!(!home.path().join("redaction-leak-summaries").exists());
    }
}
