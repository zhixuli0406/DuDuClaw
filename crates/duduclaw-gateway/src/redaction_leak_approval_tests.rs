use super::*;
use crate::approval::{ApprovalId, operator_cli_gate::Gate};
use duduclaw_auth::{UserDb, UserRole};

fn request() -> Request {
    Request { agent: "hr-a".into(), tool: "db_select".into(), arguments_digest: "a".repeat(64), keep: false }
}
fn requested(result: Gate) -> ApprovalId {
    match result { Gate::Requested(id) => id, other => panic!("expected request: {other:?}") }
}
fn fixture() -> (crate::fs_safe::GatewayTestHome, ApprovalBroker, UserDb, String) {
    let home = crate::fs_safe::gateway_test_home();
    let db = UserDb::new(&home.path().join("users.db")).unwrap();
    let admin = db.create_user("admin@example.invalid", "Admin", "fixture-password-only", UserRole::Admin).unwrap();
    let broker = ApprovalBroker::open(home.path()).unwrap();
    (home, broker, db, format!("dashboard:{}", admin.id))
}

#[tokio::test]
async fn leak_test_requires_approval_and_consumes_it_once() {
    let (home, broker, _db, admin) = fixture();
    let req = request();
    let id = requested(request_or_claim(home.path(), &broker, &req, Utc::now()).await.unwrap());
    assert!(matches!(request_or_claim(home.path(), &broker, &req, Utc::now()).await.unwrap(), Gate::Pending(_)));
    broker.decide(&id, true, &admin).await.unwrap();
    assert!(matches!(request_or_claim(home.path(), &broker, &req, Utc::now()).await.unwrap(), Gate::Proceed(_)));
    assert!(matches!(request_or_claim(home.path(), &broker, &req, Utc::now()).await.unwrap(), Gate::Requested(_)), "used approval cannot run again");
}

#[tokio::test]
async fn leak_test_refuses_expired_approval() {
    let (home, broker, _db, admin) = fixture();
    let req = request();
    let id = requested(request_or_claim(home.path(), &broker, &req, Utc::now()).await.unwrap());
    broker.decide(&id, true, &admin).await.unwrap();
    let later = Utc::now() + chrono::Duration::seconds(TTL_SECS + 1);
    assert!(!matches!(request_or_claim(home.path(), &broker, &req, later).await.unwrap(), Gate::Proceed(_)));
    assert_eq!(broker.get(&id).await.unwrap().unwrap().invalidated_reason.as_deref(), Some("expired_or_admin_revoked"));
}

#[tokio::test]
async fn leak_test_refuses_approval_for_different_arguments_or_purpose() {
    let (home, broker, _db, admin) = fixture();
    let req = request();
    let id = requested(request_or_claim(home.path(), &broker, &req, Utc::now()).await.unwrap());
    broker.decide(&id, true, &admin).await.unwrap();
    for changed in [Request { arguments_digest: "b".repeat(64), ..req.clone() },
        Request { tool: "csv_read".into(), ..req.clone() }, Request { keep: true, ..req.clone() },
        Request { agent: "hr-b".into(), ..req.clone() }] {
        assert!(!matches!(request_or_claim(home.path(), &broker, &changed, Utc::now()).await.unwrap(), Gate::Proceed(_)));
    }
    assert_eq!(broker.get(&id).await.unwrap().unwrap().status, ApprovalStatus::Approved);
    assert!(matches!(request_or_claim(home.path(), &broker, &req, Utc::now()).await.unwrap(), Gate::Proceed(_)));
}

#[tokio::test]
async fn leak_test_refuses_revoked_admin_and_missing_identity_store() {
    let (home, broker, db, admin) = fixture();
    let req = request();
    let id = requested(request_or_claim(home.path(), &broker, &req, Utc::now()).await.unwrap());
    broker.decide(&id, true, &admin).await.unwrap();
    let id = admin.strip_prefix("dashboard:").unwrap();
    db.update_user(id, None, Some(UserRole::Employee), None).unwrap();
    assert!(!matches!(request_or_claim(home.path(), &broker, &req, Utc::now()).await.unwrap(), Gate::Proceed(_)));
    assert!(!live_admin(home.path(), Some("dashboard:missing")));
    assert!(!live_admin(home.path(), Some("channel:admin")));
    let empty = tempfile::tempdir().unwrap();
    assert!(!live_admin(empty.path(), Some("dashboard:system")));
}

#[tokio::test]
async fn leak_test_kind_is_dashboard_admin_only() {
    let (home, broker, _db, admin) = fixture();
    let spec = gate::spec_for(ACTION_KIND).unwrap();
    assert_eq!(spec.consume, gate::Consume::Once);
    assert!(crate::approval_notify::is_dashboard_only_kind(ACTION_KIND));
    let id = requested(request_or_claim(home.path(), &broker, &request(), Utc::now()).await.unwrap());
    let record = broker.get(&id).await.unwrap().unwrap();
    assert!(matches!(crate::handlers::approval_visibility::dashboard_only_reader(&record),
        crate::handlers::approval_visibility::DashboardOnlyReader::Admin));
    let mut ctx = duduclaw_auth::UserContext::admin_fallback();
    ctx.user_id = admin.strip_prefix("dashboard:").unwrap().into();
    assert!(gate::require_admin_decider(home.path(), &ctx).is_ok());
    ctx.role = UserRole::Manager;
    assert!(gate::require_admin_decider(home.path(), &ctx).is_err());
    ctx.role = UserRole::Employee;
    assert!(gate::require_admin_decider(home.path(), &ctx).is_err());
}

#[tokio::test]
async fn leak_test_gateway_unreachable_fails_closed() {
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    assert_eq!(exchange(port, &[7; 32], &request()).await.unwrap_err(), REFUSED);
}

#[tokio::test]
async fn leak_test_signed_gateway_round_trip_refuses_missing_and_used_approval() {
    let (home, broker, _db, admin) = fixture();
    let key = duduclaw_core::ensure_identity_key(home.path()).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = router(home.path().to_owned());
    let server = tokio::spawn(async move {
        axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await.unwrap();
    });
    let req = request();
    assert_eq!(exchange(port, &key, &req).await.unwrap_err(), GO_TO_DASHBOARD);
    let rows = broker.list_by_kind(ACTION_KIND).await.unwrap();
    assert_eq!(rows.len(), 1);
    broker.decide(&rows[0].id, true, &admin).await.unwrap();
    assert!(exchange(port, &key, &req).await.is_ok());
    assert_eq!(exchange(port, &key, &req).await.unwrap_err(), GO_TO_DASHBOARD);
    server.abort();
}

#[test]
fn leak_test_refuses_forged_stale_replayed_and_mismatched_gateway_responses() {
    let key = [7; 32];
    let req = request();
    let now = Utc::now().timestamp();
    let reply = Reply { request_digest: req.digest(), approval_id: "approval".into(),
        decided_by: Some("dashboard:admin".into()), proceed: true, expires_at: now + 15 };
    let body = serde_json::to_vec(&reply).unwrap();
    let signature = duduclaw_core::internal_request_signature(&key, RESPONSE_DOMAIN, &req.digest(), "time", "nonce", &body);
    assert!(verify_reply(&key, &req, "time", "nonce", &body, &signature, now).is_ok());
    for (timestamp, nonce, sig, at) in [("time", "nonce", "forged", now),
        ("time", "new-nonce", signature.as_str(), now), ("new-time", "nonce", signature.as_str(), now),
        ("time", "nonce", signature.as_str(), now + 15)] {
        assert!(verify_reply(&key, &req, timestamp, nonce, &body, sig, at).is_err());
    }
    let changed = Request { arguments_digest: "b".repeat(64), ..req };
    assert!(verify_reply(&key, &changed, "time", "nonce", &body, &signature, now).is_err());
}

#[tokio::test]
async fn leak_test_route_requires_signed_loopback_and_rejects_replay() {
    let home = crate::fs_safe::gateway_test_home();
    let key = duduclaw_core::ensure_identity_key(home.path()).unwrap();
    let state = Arc::new(RouteState { home: home.path().into(), replay: ReplayGuard::default(), rate: RateLimiter::default() });
    let body = serde_json::to_vec(&request()).unwrap();
    let timestamp = Utc::now().timestamp().to_string();
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let signature = duduclaw_core::internal_request_signature(&key, ROUTE, "operator", &timestamp, &nonce, &body);
    let mut headers = HeaderMap::new();
    for (name, value) in [(TIMESTAMP_HEADER, timestamp.as_str()), (NONCE_HEADER, nonce.as_str()), (SIGNATURE_HEADER, signature.as_str())] {
        headers.insert(name, value.parse().unwrap());
    }
    let local = "127.0.0.1:1234".parse().unwrap();
    assert_eq!(handle(State(state.clone()), ConnectInfo(local), HeaderMap::new(), body.clone().into()).await.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(handle(State(state.clone()), ConnectInfo("192.0.2.1:1234".parse().unwrap()), headers.clone(), body.clone().into()).await.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(handle(State(state.clone()), ConnectInfo(local), headers.clone(), b"{}".to_vec().into()).await.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(handle(State(state.clone()), ConnectInfo(local), headers.clone(), body.clone().into()).await.status(), StatusCode::OK);
    assert_eq!(handle(State(state), ConnectInfo(local), headers, body.into()).await.status(), StatusCode::TOO_MANY_REQUESTS);
}
