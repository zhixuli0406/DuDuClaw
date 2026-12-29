//! WP2 integration tests for RM-255 gateway wiring: sliding refresh endpoints,
//! logout and session revocation, atomic password-change handover, consistent
//! multi-entrypoint revocation, and structural ban on production legacy tokens.

use super::*;
use crate::power_local::RpcConnInfo;
use super::server_mfa::{call_with_handover, is_session_handover};
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use axum::Json;
use duduclaw_auth::api_refresh::{
    DEFAULT_ACCESS_TTL_MINS, DEFAULT_REFRESH_GRACE_SECS, DEFAULT_REFRESH_IDLE_DAYS,
    DEFAULT_REFRESH_MAX_DAYS, LegacyStatelessRefreshMode, is_api_refresh_token,
};
use duduclaw_auth::{JwtConfig, UserDb, UserRole};
use serde_json::{Value, json};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use tokio::sync::broadcast;

struct Wp2Fixture {
    _dir: tempfile::TempDir,
    state: Arc<AppState>,
    user: duduclaw_auth::User,
}

impl Wp2Fixture {
    async fn new(email: &str, password: &str, role: UserRole) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        let user_db = Arc::new(UserDb::new(&home.join("users.db")).unwrap());
        let user = user_db
            .create_user(email, "WP2 User", password, role)
            .unwrap();
        let jwt_config = Arc::new(JwtConfig::new(b"rm255-wp2-gateway-test-secret-32-bytes"));
        std::fs::write(home.join("config.toml"), "[auth]\nmfa_enforced = false\n").unwrap();
        let handler = MethodHandler::new(home.clone()).await;
        handler
            .set_user_db(user_db.clone(), jwt_config.clone())
            .await;
        let (tx, _) = broadcast::channel(16);
        let (event_tx, _) = broadcast::channel(16);
        let state = Arc::new(AppState {
            auth: AuthManager::new(None),
            handler: Arc::new(handler),
            tx,
            event_tx,
            prepared_events: Default::default(),
            user_db,
            jwt_config,
            otp_delivery: Arc::new(crate::otp_delivery::ConfigOtpDeliverer::new(
                home.clone(),
                reqwest::Client::new(),
            )),
            home_dir: home,
        });
        Self {
            _dir: dir,
            state,
            user,
        }
    }
}

fn peer(last_octet: u8) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, last_octet)), 43000)
}

fn client_headers(ua: &str, client_hint: Option<&str>) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(header::USER_AGENT, ua.parse().unwrap());
    if let Some(hint) = client_hint {
        headers.insert("x-duduclaw-client", hint.parse().unwrap());
    }
    headers
}

fn bearer_headers(token: &str, ua: &str) -> HeaderMap {
    let mut headers = client_headers(ua, Some("web/1.90"));
    headers.insert(
        header::AUTHORIZATION,
        format!("Bearer {token}").parse().unwrap(),
    );
    headers
}

async fn json_body(response: axum::response::Response) -> (StatusCode, HeaderMap, Value) {
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let body = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
    (status, headers, body)
}

#[test]
fn auth_config_parses_defaults_sanitizes_out_of_range_and_fails_closed() {
    let default_policy = crate::auth_config::parse_from_toml("");
    assert_eq!(default_policy.access_ttl_mins, DEFAULT_ACCESS_TTL_MINS);
    assert_eq!(default_policy.refresh_idle_days, DEFAULT_REFRESH_IDLE_DAYS);
    assert_eq!(default_policy.refresh_max_days, DEFAULT_REFRESH_MAX_DAYS);
    assert_eq!(default_policy.refresh_grace_secs, DEFAULT_REFRESH_GRACE_SECS);
    assert_eq!(
        default_policy.legacy_stateless_refresh_mode,
        LegacyStatelessRefreshMode::Grace
    );

    let custom = crate::auth_config::parse_from_toml(
        "[auth]\naccess_ttl_mins = 15\nrefresh_idle_days = 14\nrefresh_max_days = 60\nrefresh_grace_secs = 20\nlegacy_stateless_refresh_mode = \"reject\"\n",
    );
    assert_eq!(custom.access_ttl_mins, 15);
    assert_eq!(custom.refresh_idle_days, 14);
    assert_eq!(custom.refresh_max_days, 60);
    assert_eq!(custom.refresh_grace_secs, 20);
    assert_eq!(
        custom.legacy_stateless_refresh_mode,
        LegacyStatelessRefreshMode::Reject
    );

    // Out-of-range values fail closed to safe defaults, never minting infinite tokens.
    let invalid = crate::auth_config::parse_from_toml(
        "[auth]\naccess_ttl_mins = 999999\nrefresh_idle_days = 0\nrefresh_max_days = 9999\nrefresh_grace_secs = 999\nlegacy_stateless_refresh_mode = \"unexpected\"\n",
    );
    assert_eq!(invalid.access_ttl_mins, DEFAULT_ACCESS_TTL_MINS);
    assert_eq!(invalid.refresh_idle_days, DEFAULT_REFRESH_IDLE_DAYS);
    assert_eq!(invalid.refresh_max_days, DEFAULT_REFRESH_MAX_DAYS);
    assert_eq!(invalid.refresh_grace_secs, DEFAULT_REFRESH_GRACE_SECS);
    assert_eq!(
        invalid.legacy_stateless_refresh_mode,
        LegacyStatelessRefreshMode::Reject
    );
}

#[tokio::test]
async fn login_refresh_grace_window_and_fp_mismatch_revocation() {
    let f = Wp2Fixture::new("slide@example.test", "correct-horse-battery", UserRole::Admin).await;
    let ua = "Mozilla/5.0 Chrome/130.0";
    let (status, headers, login) = json_body(
        handle_login(
            State(f.state.clone()),
            ConnectInfo(peer(10)),
            client_headers(ua, Some("web/1.90")),
            Json(LoginRequest {
                email: "slide@example.test".into(),
                password: "correct-horse-battery".into(),
            }),
        )
        .await
        .into_response(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let rt0 = login["refresh_token"].as_str().unwrap().to_owned();
    let access0 = login["access_token"].as_str().unwrap().to_owned();
    assert!(is_api_refresh_token(&rt0));
    assert!(authenticate_jwt(&f.state, &access0).is_ok());
    // Refresh bearer token must never be accepted as an access JWT.
    assert!(authenticate_jwt(&f.state, &rt0).is_err());

    // First rotation advances generation 0 -> 1.
    let (status, headers, rot1) = json_body(
        handle_refresh(
            State(f.state.clone()),
            ConnectInfo(peer(10)),
            client_headers(ua, Some("web/1.90")),
            Json(RefreshRequest {
                refresh_token: rt0.clone(),
            }),
        )
        .await
        .into_response(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let rt1 = rot1["refresh_token"].as_str().unwrap().to_owned();
    let access1 = rot1["access_token"].as_str().unwrap().to_owned();
    assert_ne!(rt0, rt1);
    assert!(is_api_refresh_token(&rt1));
    assert!(authenticate_jwt(&f.state, &access1).is_ok());

    // Same-fingerprint replay within the 10s grace window succeeds (hit 1 of 2)
    // and returns the same rotated refresh token without bumping generation.
    let (status, _, grace1) = json_body(
        handle_refresh(
            State(f.state.clone()),
            ConnectInfo(peer(10)),
            client_headers(ua, Some("web/1.90")),
            Json(RefreshRequest {
                refresh_token: rt0.clone(),
            }),
        )
        .await
        .into_response(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(grace1["refresh_token"].as_str(), Some(rt1.as_str()));

    // Different fingerprint replaying the old generation immediately revokes the family.
    let (status, _, _) = json_body(
        handle_refresh(
            State(f.state.clone()),
            ConnectInfo(peer(99)),
            client_headers("AttackerUA/1.0", Some("web/1.90")),
            Json(RefreshRequest {
                refresh_token: rt0.clone(),
            }),
        )
        .await
        .into_response(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(authenticate_jwt(&f.state, &access1).is_err());

    // Even the latest rotated token rt1 is now dead after family revocation.
    let (status, _, _) = json_body(
        handle_refresh(
            State(f.state.clone()),
            ConnectInfo(peer(10)),
            client_headers(ua, Some("web/1.90")),
            Json(RefreshRequest {
                refresh_token: rt1,
            }),
        )
        .await
        .into_response(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn logout_and_sessions_revoke_enforce_owner_isolation_and_multi_gate_revocation() {
    let f = Wp2Fixture::new("owner@example.test", "fixture password", UserRole::Admin).await;
    let other = f
        .state
        .user_db
        .create_user("other@example.test", "Other", "other-pass-1234", UserRole::Employee)
        .unwrap();

    // Mint two sessions for owner and one for other.
    let (_, _, s1) = json_body(
        handle_login(
            State(f.state.clone()),
            ConnectInfo(peer(21)),
            client_headers("BrowserA/1.0", Some("web/1.90")),
            Json(LoginRequest {
                email: "owner@example.test".into(),
                password: "fixture password".into(),
            }),
        )
        .await
        .into_response(),
    )
    .await;
    let (_, _, s2) = json_body(
        handle_login(
            State(f.state.clone()),
            ConnectInfo(peer(22)),
            client_headers("BrowserB/1.0", Some("web/1.90")),
            Json(LoginRequest {
                email: "owner@example.test".into(),
                password: "fixture password".into(),
            }),
        )
        .await
        .into_response(),
    )
    .await;
    let other_session = crate::auth_config::issue_test_api_session(
        &f.state.user_db,
        &f.state.jwt_config,
        &other,
        &[],
    )
    .unwrap();

    let access1 = s1["access_token"].as_str().unwrap();
    let rt1 = s1["refresh_token"].as_str().unwrap();
    let sid1 = s1["session_id"].as_str().unwrap();
    let access2 = s2["access_token"].as_str().unwrap();
    let sid2 = s2["session_id"].as_str().unwrap();

    // GET /api/sessions lists both sessions and marks current accurately.
    let (status, _, list) = json_body(
        handle_sessions_list(State(f.state.clone()), bearer_headers(access1, "BrowserA/1.0"))
            .await
            .into_response(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let sessions = list["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 2);
    assert!(sessions.iter().any(|s| s["id"] == sid1 && s["current"] == true));
    assert!(sessions.iter().any(|s| s["id"] == sid2 && s["current"] == false));

    // Horizontal revocation attempt by `other` against owner's sid2 must revoke 0 rows.
    let (status, _, horiz) = json_body(
        handle_sessions_revoke(
            State(f.state.clone()),
            bearer_headers(&other_session.access_token, "Other/1.0"),
            Json(SessionsRevokeRequest {
                id: Some(sid2.into()),
                all: false,
            }),
        )
        .await
        .into_response(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(horiz["revoked"], 0);
    assert!(authenticate_jwt(&f.state, access2).is_ok());

    // Owner revokes sid2; all core verification gates immediately reject sid2 while sid1 stays live.
    let (status, _, rev2) = json_body(
        handle_sessions_revoke(
            State(f.state.clone()),
            bearer_headers(access1, "BrowserA/1.0"),
            Json(SessionsRevokeRequest {
                id: Some(sid2.into()),
                all: false,
            }),
        )
        .await
        .into_response(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rev2["revoked"], 1);

    // Core gate 1: gateway authenticate_jwt
    assert!(authenticate_jwt(&f.state, access2).is_err());
    assert!(authenticate_jwt(&f.state, access1).is_ok());
    // Core gate 2 & 3: webchat::authenticate_with & webchat_credential_valid
    assert!(crate::webchat::authenticate_with(&f.state.jwt_config, &f.state.user_db, access2).is_err());
    assert!(crate::webchat::authenticate_with(&f.state.jwt_config, &f.state.user_db, access1).is_ok());
    // Core gate 4: google_signin::routes::me::live_user via shared remember_session_valid
    let now = chrono::Utc::now().timestamp();
    assert!(!f.state.user_db.remember_session_valid(Some(sid2), &f.user.id, now).unwrap());
    assert!(f.state.user_db.remember_session_valid(Some(sid1), &f.user.id, now).unwrap());
    // Core gate 5: computer_use_sessions ViewTicket::credential_valid
    let claims2 = f.state.jwt_config.verify_access_token(access2).unwrap();
    let ctx2 = duduclaw_auth::UserContext::from_claims(&claims2, false).unwrap();
    let ticket2 = crate::computer_use_sessions::live_view::ViewTicket {
        agent_id: "alice".into(),
        session_id: "cu-1".into(),
        ctx: ctx2,
        expires: std::time::Instant::now() + std::time::Duration::from_secs(30),
        access_expires: Some(u64::MAX),
        dashboard_session: Some(sid2.into()),
        dashboard_issued_at: Some(claims2.iat),
    };
    assert!(!ticket2.credential_valid(&f.state.home_dir));

    // POST /api/logout revokes sid1 and rejects subsequent refresh and access.
    let (status, _, _) = json_body(
        handle_logout(
            State(f.state.clone()),
            bearer_headers(access1, "BrowserA/1.0"),
            Some(Json(LogoutRequest {
                refresh_token: Some(rt1.into()),
            })),
        )
        .await
        .into_response(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(authenticate_jwt(&f.state, access1).is_err());
    let (status, _, _) = json_body(
        handle_refresh(
            State(f.state.clone()),
            ConnectInfo(peer(21)),
            client_headers("BrowserA/1.0", Some("web/1.90")),
            Json(RefreshRequest {
                refresh_token: rt1.into(),
            }),
        )
        .await
        .into_response(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn api_refresh_and_logout_return_retryable_errors_when_revocation_storage_fails() {
    let f = Wp2Fixture::new("storage@example.test", "storage-fixture-1", UserRole::Admin).await;
    let session = crate::auth_config::issue_test_api_session(
        &f.state.user_db, &f.state.jwt_config, &f.user, &[],
    ).unwrap();
    let db = rusqlite::Connection::open(f.state.home_dir.join("users.db")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fixture_fail_family_write BEFORE UPDATE ON api_refresh_families
         BEGIN SELECT RAISE(ABORT, 'fixture storage failure'); END;",
    ).unwrap();

    let response = handle_refresh(
        State(f.state.clone()), ConnectInfo(peer(241)), client_headers("Fixture", Some("web/1.90")),
        Json(RefreshRequest { refresh_token: session.refresh_token.clone() }),
    ).await.into_response();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);

    let response = handle_logout(
        State(f.state.clone()), HeaderMap::new(),
        Some(Json(LogoutRequest { refresh_token: Some(session.refresh_token) })),
    ).await.into_response();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);

    let response = handle_logout(
        State(f.state.clone()), bearer_headers(&session.access_token, "Fixture"), None,
    ).await.into_response();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(authenticate_jwt(&f.state, &session.access_token).is_ok());

    db.execute_batch("DROP TRIGGER fixture_fail_family_write;").unwrap();
    let response = handle_logout(
        State(f.state.clone()), bearer_headers(&session.access_token, "Fixture"), None,
    ).await.into_response();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(authenticate_jwt(&f.state, &session.access_token).is_err());
}

#[tokio::test]
async fn forced_password_change_admin_local_hands_over_session_and_invalidates_other_devices() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_path_buf();
    let user_db = Arc::new(UserDb::new(&home.join("users.db")).unwrap());
    let initial_pw = user_db
        .ensure_default_admin()
        .unwrap()
        .expect("bootstrap admin password");
    let admin = user_db
        .list_users()
        .unwrap()
        .into_iter()
        .find(|u| u.email == "admin@local")
        .unwrap();
    assert!(admin.must_change_password);
    assert_eq!(admin.credential_epoch, 0);

    let jwt_config = Arc::new(JwtConfig::new(b"rm255-wp2-admin-handover-secret-32b!!"));
    let handler = MethodHandler::new(home.clone()).await;
    handler
        .set_user_db(user_db.clone(), jwt_config.clone())
        .await;
    let (tx, _) = broadcast::channel(16);
    let (event_tx, _) = broadcast::channel(16);
    let state = Arc::new(AppState {
        auth: AuthManager::new(None),
        handler: Arc::new(handler),
        tx,
        event_tx,
        prepared_events: Default::default(),
        user_db: user_db.clone(),
        jwt_config: jwt_config.clone(),
        otp_delivery: Arc::new(crate::otp_delivery::ConfigOtpDeliverer::new(
            home.clone(),
            reqwest::Client::new(),
        )),
        home_dir: home,
    });

    // Two devices sign in as bootstrap admin@local before password change.
    let device_a = crate::auth_config::issue_test_api_session(&user_db, &jwt_config, &admin, &[]).unwrap();
    let device_b = crate::auth_config::issue_test_api_session(&user_db, &jwt_config, &admin, &[]).unwrap();
    let mut ctx_a = authenticate_jwt(&state, &device_a.access_token).unwrap();
    assert!(ctx_a.must_change_password);
    assert!(is_session_handover("users.change_password"));

    let claims = jwt_config.verify_access_token(&device_a.access_token).unwrap();
    let call = crate::google_personal::DASHBOARD_IAT.scope(
        Some(claims.iat),
        crate::mfa::ACCESS_EXPIRY.scope(
            Some(claims.exp),
            crate::google_personal::DASHBOARD_SESSION.scope(
                Some((ctx_a.user_id.clone(), device_a.session_id.clone())),
                call_with_handover(
                    &state,
                    "users.change_password",
                    json!({
                        "current_password": initial_pw,
                        "new_password": "new-strong-admin-password-123"
                    }),
                    &ctx_a,
                    RpcConnInfo::internal(),
                ),
            ),
        ),
    ).await;
    let crate::protocol::WsFrame::Response {
        ok: true,
        payload: Some(payload),
        ..
    } = call.response
    else {
        panic!("expected ok response from users.change_password");
    };
    let new_access = payload["access_token"].as_str().unwrap();
    let new_refresh = payload["refresh_token"].as_str().unwrap();
    assert!(is_api_refresh_token(new_refresh));

    // Handover updates the live socket context cleanly with cleared must_change_password.
    let handover = call.handover.expect("users.change_password must produce handover");
    let mut session = Some((admin.id.clone(), device_a.session_id.clone()));
    let mut expires = Some(u64::MAX);
    handover.apply(&mut ctx_a, &mut session, &mut expires);
    assert!(!ctx_a.must_change_password);
    assert_eq!(ctx_a.credential_epoch, 1);
    assert_eq!(
        session.as_ref().map(|(u, _)| u.as_str()),
        Some(admin.id.as_str())
    );

    // Replacement access token authenticates cleanly; old device A and device B tokens fail immediately.
    let fresh_ctx = authenticate_jwt(&state, new_access).unwrap();
    assert!(!fresh_ctx.must_change_password);
    assert_eq!(fresh_ctx.credential_epoch, 1);
    assert!(authenticate_jwt(&state, &device_a.access_token).is_err());
    assert!(authenticate_jwt(&state, &device_b.access_token).is_err());

    // HTTP POST /api/change-password also returns replacement tokens and keeps
    // owner_authenticated = 0 (P2-I5) because it verifies Bearer only.
    let (status, _, http_res) = json_body(
        handle_change_password(
            State(state.clone()),
            bearer_headers(new_access, "BrowserA/1.0"),
            Json(ChangePasswordRequest {
                new_password: "second-strong-admin-password-456".into(),
            }),
        )
        .await
        .into_response(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let http_access = http_res["access_token"].as_str().unwrap();
    let http_refresh = http_res["refresh_token"].as_str().unwrap();
    assert!(is_api_refresh_token(http_refresh));
    assert!(authenticate_jwt(&state, http_access).is_ok());
    assert!(authenticate_jwt(&state, new_access).is_err());
}

#[tokio::test]
async fn admin_users_revoke_sessions_immediately_invalidates_api_refresh_family() {
    let f = Wp2Fixture::new("boss@example.test", "boss-pass-1234", UserRole::Admin).await;
    f.state.handler.set_test_edition(Some(duduclaw_core::EditionProfile::Enterprise)).await;
    let emp = f
        .state
        .user_db
        .create_user("emp@example.test", "Emp", "emp-pass-1234", UserRole::Employee)
        .unwrap();
    let boss_session = crate::auth_config::issue_test_api_session(
        &f.state.user_db,
        &f.state.jwt_config,
        &f.user,
        &[],
    )
    .unwrap();
    let emp_session = crate::auth_config::issue_test_api_session(
        &f.state.user_db,
        &f.state.jwt_config,
        &emp,
        &[],
    )
    .unwrap();
    let boss_ctx = authenticate_jwt(&f.state, &boss_session.access_token).unwrap();
    assert!(authenticate_jwt(&f.state, &emp_session.access_token).is_ok());

    let response = f
        .state
        .handler
        .handle(
            "users.revoke_sessions",
            json!({"user_id": emp.id}),
            &boss_ctx,
        )
        .await;
    assert!(matches!(
        response,
        crate::protocol::WsFrame::Response { ok: true, .. }
    ), "{response:?}");
    assert!(authenticate_jwt(&f.state, &emp_session.access_token).is_err());
    assert!(crate::webchat::authenticate_with(
        &f.state.jwt_config,
        &f.state.user_db,
        &emp_session.access_token
    )
    .is_err());
}

#[test]
fn gateway_production_code_never_calls_legacy_issue_session_tokens() {
    fn walk(dir: &Path, hits: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().and_then(|s| s.to_str()) == Some("tests") {
                    continue;
                }
                walk(&path, hits);
                continue;
            }
            if path.extension().and_then(|s| s.to_str()) != Some("rs") {
                continue;
            }
            let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if name.ends_with("_tests.rs") || name == "tests.rs" {
                continue;
            }
            let src = std::fs::read_to_string(&path).unwrap();
            let prod = src.split("#[cfg(test)]").next().unwrap_or(&src);
            for needle in ["issue_session_tokens(", "issue_refresh_token("] {
                if prod.contains(needle) {
                    hits.push(format!("{}: {needle}", path.display()));
                }
            }
        }
    }

    let mut hits = Vec::new();
    walk(Path::new(env!("CARGO_MANIFEST_DIR")).join("src").as_path(), &mut hits);
    assert!(
        hits.is_empty(),
        "production gateway code must not call legacy stateless refresh issuers: {hits:?}"
    );
}
