use super::*;
use duduclaw_core::company_tools::{self, ToolSource, DefaultPolicy, Origin};
use crate::remote_mcp::{company_store::{CompanyDefinition, CompanySecrets, CompanyServerRecord, OAuthClientDefinition},
    member_store::{MemberSecrets, MemberServerRecord}, store::AuthKind};

const AT: &str = "2026-12-09T00:00:00Z";
pub(crate) struct Fixture { pub home: tempfile::TempDir, pub run: RunRecord }
pub(crate) fn fixture() -> Fixture {
    #[cfg(unix)]
    let home = tempfile::tempdir_in("/tmp").unwrap();
    #[cfg(windows)]
    let home = tempfile::tempdir().unwrap();
    let db = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
    let user = db.create_user("member@example.test", "Member", "password123", duduclaw_auth::UserRole::Employee).unwrap();
    crate::company_tools_migrate::initialize_fixture(home.path(), |w| {
        w.upsert_source(&ToolSource { server: "service".into(), kind: SourceKind::Remote, display_name: None,
            enabled: true, auth_mode: AuthMode::Member, default_policy: DefaultPolicy::AskAll, origin: Origin::Remote,
            added_at: AT.into(), added_by: "admin".into(), updated_at: AT.into(), updated_by: "admin".into() })?;
        w.assign("service", "worker", AT, "admin")?;
        w.set_consent(&user.id, "service", "worker", Some(AT))
    }).unwrap();
    definition(home.path(), "https://example.com");
    member_store::upsert(home.path(), MemberServerRecord::new(&user.id, "service", None), &tokens("alice-token")).unwrap();
    Fixture { home, run: RunRecord { agent_id: "worker".into(), employee_id: None, incarnation: None,
        principal: Principal::Human { user_id: user.id }, session_id: None, turn_id: "member-turn".into(), task_id: None,
        runtime: "claude".into(), bridge_explore: false, bridge_egress_turn: None, issued_at: 0, issued_at_exact: chrono::Utc::now(), expires_at: u64::MAX } }
}
fn user(f: &Fixture) -> &str { match &f.run.principal { Principal::Human { user_id } => user_id, _ => panic!() } }
fn tokens(token: &str) -> MemberSecrets {
    MemberSecrets { access_token: Zeroizing::new(token.into()), refresh_token: Some(Zeroizing::new("refresh-old".into())), scope: None }
}
fn definition(home: &Path, base: &str) {
    company_store::upsert(home, CompanyServerRecord::new("service", AuthMode::Member, AuthKind::Oauth),
        &CompanySecrets { definition: CompanyDefinition { url: Zeroizing::new(format!("{base}/mcp")),
            oauth: Some(OAuthClientDefinition { issuer: Zeroizing::new(base.into()), token_endpoint: Zeroizing::new(format!("{base}/token")),
                client_id: Zeroizing::new("client".into()), client_secret: None, token_endpoint_auth: "none".into(),
                resource: Zeroizing::new(format!("{base}/mcp")), scope: None, revocation_endpoint: None, redirect_uri: None }),
            headers: vec![] }, ..Default::default() }).unwrap();
}
fn request() -> Request { Request { agent: "worker".into(), server: "service".into(), force_refresh: false, seen_digest: None } }
async fn grant(f: &Fixture) -> Result<Grant, &'static str> { deliver(f.home.path(), &f.run, request(), &|| true).await }
fn failure(result: Result<Grant, &'static str>) -> &'static str { match result { Err(e) => e, Ok(_) => panic!("unexpected credential delivery") } }

#[tokio::test]
async fn background_principal_refused() {
    let mut f = fixture();
    for kind in ["schedule", "heartbeat", "autopilot", "public_visitor"] {
        f.run.principal = Principal::Background { kind: kind.into() };
        assert_eq!(failure(grant(&f).await), "no_person");
    }
}
#[tokio::test]
async fn agent_mismatch_refused() {
    let f = fixture();
    let mut r = request(); r.agent = "other".into();
    assert_eq!(failure(deliver(f.home.path(), &f.run, r, &|| true).await), "agent_mismatch");
}
#[tokio::test]
async fn unassigned_agent_refused() {
    let f = fixture();
    company_tools::store::write(f.home.path(), |w| w.unassign("service", "worker")).unwrap();
    assert_eq!(failure(grant(&f).await), "not_assigned");
}
#[tokio::test]
async fn no_consent_refused() {
    let f = fixture();
    company_tools::store::write(f.home.path(), |w| w.set_consent(user(&f), "service", "worker", None)).unwrap();
    assert_eq!(failure(grant(&f).await), "no_consent");
}
#[tokio::test]
async fn inactive_user_refused() {
    let f = fixture();
    let db = rusqlite::Connection::open(f.home.path().join("users.db")).unwrap();
    for sql in ["UPDATE users SET status='suspended'", "UPDATE users SET status='active', must_change_password=1"] {
        db.execute(sql, []).unwrap();
        assert_eq!(failure(grant(&f).await), "inactive");
    }
}
#[tokio::test]
async fn a_turn_never_receives_b_token() {
    let f = fixture();
    member_store::upsert(f.home.path(), MemberServerRecord::new("bob", "service", None), &tokens("bob-token")).unwrap();
    assert_eq!(grant(&f).await.unwrap().authorization.as_str(), "Bearer alice-token");
    member_store::remove(f.home.path(), user(&f), "service").unwrap();
    assert_eq!(failure(grant(&f).await), "not_connected");
    assert!(serde_json::from_value::<Request>(json!({"agent":"worker","server":"service","user_id":"bob"})).is_err());
}
#[tokio::test]
async fn revocation_effective_next_call() {
    let f = fixture();
    assert!(grant(&f).await.is_ok());
    company_tools::store::write(f.home.path(), |w| w.set_consent(user(&f), "service", "worker", None)).unwrap();
    assert_eq!(failure(grant(&f).await), "no_consent");
    company_tools::store::write(f.home.path(), |w| w.set_consent(user(&f), "service", "worker", Some(AT))).unwrap();
    assert!(grant(&f).await.is_ok());
    super::super::connect::disconnect_member(f.home.path(), user(&f), "service").unwrap();
    assert!(!cache().lock().unwrap().contains_key(&(f.home.path().to_owned(), user(&f).into(), "service".into())));
    assert_eq!(failure(grant(&f).await), "not_connected");
}
#[tokio::test]
async fn refused_audit_rate_limited() {
    let mut f = fixture(); f.run.principal = Principal::Background { kind: "schedule".into() };
    for _ in 0..10 { assert!(grant(&f).await.is_err()); }
    let log = std::fs::read_to_string(f.home.path().join("security_audit.jsonl")).unwrap();
    assert_eq!(log.lines().filter(|line| line.contains("member_tool_credential_refused")).count(), 1);
    assert!(!log.contains("alice-token"));
}
#[tokio::test]
async fn issued_audit_once_per_run_and_server() {
    let f = fixture();
    for _ in 0..3 { assert!(grant(&f).await.is_ok()); }
    let log = std::fs::read_to_string(f.home.path().join("security_audit.jsonl")).unwrap();
    assert_eq!(log.lines().filter(|line| line.contains("member_tool_credential_issued")).count(), 1);
}
#[tokio::test]
async fn refresh_happens_under_lock() {
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
    let f = fixture();
    let calls = Arc::new(AtomicUsize::new(0));
    let state = calls.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    definition(f.home.path(), &base);
    let app = axum::Router::new().route("/token", axum::routing::post(move |axum::Form(form): axum::Form<HashMap<String, String>>| {
        let calls = state.clone();
        async move {
            assert_eq!(form["refresh_token"], "refresh-old");
            calls.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(40)).await;
            axum::Json(json!({"access_token":"rotated-access","refresh_token":"rotated-refresh","token_type":"Bearer","expires_in":3600}))
        }
    }));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
    member_store::upsert(f.home.path(), MemberServerRecord::new(user(&f), "service", Some(1)), &tokens("expired")).unwrap();
    let (a, b) = tokio::join!(grant(&f), grant(&f));
    assert_eq!(a.unwrap().authorization.as_str(), "Bearer rotated-access");
    assert_eq!(b.unwrap().authorization.as_str(), "Bearer rotated-access");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(member_store::load_connected(f.home.path(), user(&f), "service").unwrap().1.refresh_token.unwrap().as_str(), "rotated-refresh");
    // A concurrent 401 for the old access token must reuse the rotation.
    let mut r = request(); r.force_refresh = true; r.seen_digest = Some(scoped_auth::digest("Bearer expired"));
    assert!(deliver(f.home.path(), &f.run, r, &|| true).await.is_ok());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.abort();
}
#[tokio::test]
async fn invalid_grant_marks_only_the_current_member_needs_reauth() {
    let f = fixture();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    definition(f.home.path(), &format!("http://{}", listener.local_addr().unwrap()));
    let app = axum::Router::new().route("/token", axum::routing::post(|| async {
        (axum::http::StatusCode::BAD_REQUEST, axum::Json(json!({"error":"invalid_grant"})))
    }));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
    member_store::upsert(f.home.path(), MemberServerRecord::new(user(&f), "service", Some(1)), &tokens("expired")).unwrap();
    assert_eq!(failure(grant(&f).await), "not_connected");
    assert_eq!(member_store::get(f.home.path(), user(&f), "service").unwrap().unwrap().status, ConnStatus::NeedsReauth);
    server.abort();
}
#[tokio::test]
async fn revoked_run_and_unreadable_users_refuse_even_with_cached_token() {
    let f = fixture();
    assert!(grant(&f).await.is_ok());
    assert_eq!(failure(deliver(f.home.path(), &f.run, request(), &|| false).await), "inactive");
    std::fs::rename(f.home.path().join("users.db"), f.home.path().join("users-offline.db")).unwrap();
    assert_eq!(failure(grant(&f).await), "inactive");
}
#[tokio::test]
async fn events_subscribe_refuses_member_server() {
    let f = fixture();
    let error = crate::mcp_events::service::subscribe(f.home.path(), "worker", "service", &["changed".into()],
        crate::mcp_events::store::EventMode::Explore).await.unwrap_err();
    assert!(error.contains("個人帳號"));
}

#[test]
fn native_protected_mode_refuses_member_credentials_without_isolation() {
    let f = fixture();
    let sources = duduclaw_core::protected_mode::Sources {
        env: Some(duduclaw_core::protected_mode::MODE_VALUE.into()),
        marker: f.home.path().join("absent-marker"), service_home: f.home.path().join("absent-service"),
    };
    duduclaw_core::protected_mode::with_thread_sources(sources, || {
        assert_eq!(authorize(f.home.path(), &f.run, &request()).unwrap_err(), "protected_mode");
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        assert_eq!(failure(rt.block_on(grant(&f))), "protected_mode");
    });
}

#[tokio::test]
async fn changed_cached_record_cannot_skip_authenticated_metadata() {
    let f = fixture();
    assert!(grant(&f).await.is_ok());
    let path = member_store::store_path(f.home.path());
    let mut file: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    file["servers"][0]["access_expires_at"] = json!(chrono::Utc::now().timestamp() + 3600);
    std::fs::write(path, serde_json::to_vec(&file).unwrap()).unwrap();
    assert_eq!(failure(grant(&f).await), "not_connected");
}


#[tokio::test]
async fn bridge_bootstrap_consumes_private_frame_before_mcp_input() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use duduclaw_core::run_credential::{ipc, ProcessIdentity};
    let capability = RunCredential::from_bytes(&[91; 32]);
    #[cfg(unix)]
    let endpoint = "unix:v1:/tmp/bridge-bootstrap-test";
    #[cfg(windows)]
    let endpoint = r"pipe:v1:\\.\pipe\duduclaw-identity-abcdef";
    let pin = ipc::encode_server_identity(ProcessIdentity::read(std::process::id()).unwrap());
    let (mut sender, mut receiver) = tokio::io::duplex(4096);
    ipc::write_frame(&mut sender, &json!({"credential":capability.expose(),"endpoint":endpoint,"server_identity":pin}), ipc::MAX_REQUEST).await.unwrap();
    sender.write_all(b"MCP").await.unwrap();
    let credential = BridgeCredential::from_bootstrap(&mut receiver).await.unwrap();
    assert_eq!(credential.credential.expose(), capability.expose());
    let mut next = [0u8; 3];
    receiver.read_exact(&mut next).await.unwrap();
    assert_eq!(&next, b"MCP");
    ipc::write_frame(&mut sender, &json!({"credential":capability.expose(),"endpoint":"https://invalid","server_identity":"v1:1:1"}), ipc::MAX_REQUEST).await.unwrap();
    assert!(BridgeCredential::from_bootstrap(&mut receiver).await.is_none());
}
