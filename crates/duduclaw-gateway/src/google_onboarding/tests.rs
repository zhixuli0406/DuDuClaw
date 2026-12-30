use super::*;
use crate::handlers::MethodHandler;
use crate::protocol::WsFrame;
use duduclaw_auth::{JwtConfig, UserDb, UserRole};
use serde_json::{Value, json};
use std::sync::Arc;

fn canary_secret() -> String {
    ["GOCSPX", "TEST", "CANARY", "9999"].join("-")
}

fn ok_payload(frame: WsFrame) -> Value {
    match frame {
        WsFrame::Response {
            ok: true,
            payload: Some(p),
            ..
        } => p,
        other => panic!("expected ok response, got: {other:?}"),
    }
}

fn err_payload(frame: WsFrame) -> Value {
    match frame {
        WsFrame::Response {
            ok: false,
            error: Some(e),
            ..
        } => e,
        other => panic!("expected error response, got: {other:?}"),
    }
}

fn temp_home(config_toml: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("config.toml"), config_toml).unwrap();
    dir
}

fn web_client_json(redirect_uris: &[&str], project_id: Option<&str>) -> String {
    let secret = canary_secret();
    let mut section = json!({
        "client_id": "1234567890-abcdef.apps.googleusercontent.com",
        "client_secret": secret,
        "auth_uri": "https://accounts.google.com/o/oauth2/auth",
        "token_uri": "https://oauth2.googleapis.com/token",
        "redirect_uris": redirect_uris,
    });
    if let Some(pid) = project_id {
        section["project_id"] = json!(pid);
    }
    json!({ "web": section }).to_string()
}

fn installed_client_json(redirect_uris: &[&str]) -> String {
    let secret = canary_secret();
    json!({
        "installed": {
            "client_id": "9876543210-desktop.apps.googleusercontent.com",
            "project_id": "duduclaw-local-123456",
            "auth_uri": "https://accounts.google.com/o/oauth2/auth",
            "token_uri": "https://oauth2.googleapis.com/token",
            "client_secret": secret,
            "redirect_uris": redirect_uris,
        }
    })
    .to_string()
}

#[test]
fn redirect_uri_planner_emits_all_three_callbacks_and_preserves_subpath() {
    let home = temp_home(
        "[dashboard]\npublic_url = \"https://corp.example.com/dudu\"\n",
    );
    let plan = redirect_uris::build_plan(home.path(), false);
    assert!(plan.public_url_error.is_none());
    assert!(plan.using_public_url);
    assert_eq!(plan.all.len(), 3);
    assert_eq!(
        plan.recommended,
        vec![
            "https://corp.example.com/dudu/api/mcp/oauth/callback",
            "https://corp.example.com/dudu/api/me/google/callback",
            "https://corp.example.com/dudu/api/login/google/callback",
        ]
    );
    assert_eq!(plan.required.len(), 3);

    // Invalid public_url fails closed.
    let bad_home = temp_home("[dashboard]\npublic_url = \"http://evil.example.com/sub\"\n");
    let bad_plan = redirect_uris::build_plan(bad_home.path(), false);
    assert!(bad_plan.public_url_error.is_some());
    assert!(bad_plan.base_url.is_none());
    assert!(bad_plan.all.is_empty());
}

#[test]
fn state_machine_persists_skips_workspace_internal_and_locks_project_id() {
    let home = temp_home("[gateway]\nport = 18889\n");

    // Fresh inspect is not resumable and project-scoped URLs are gated until lock.
    let initial = inspect(home.path(), false).unwrap();
    assert!(!initial.resumable);
    assert_eq!(initial.state.step, state::OnboardingStep::Account);
    assert!(initial.step_urls.project_create.contains("hl=en"));
    assert!(initial.step_urls.enable_apis.is_none());
    assert!(initial.step_urls.client_create.is_none());

    // Cannot jump to `apis` without locking Project ID.
    let err = apply_update(
        home.path(),
        false,
        OnboardingUpdatePatch {
            step: Some(state::OnboardingStep::Apis),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(err.contains("Project ID"));

    // Setting a Workspace email auto-infers WorkspaceInternal.
    let after_email = apply_update(
        home.path(),
        false,
        OnboardingUpdatePatch {
            target_email: Some("Alice@Company.Example".to_string()),
            advance: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(after_email.resumable);
    assert_eq!(after_email.state.account_type, state::AccountType::WorkspaceInternal);
    assert_eq!(after_email.state.target_email.as_deref(), Some("alice@company.example"));
    assert_eq!(after_email.state.step, state::OnboardingStep::Project);

    // Lock Project ID by pasting a full GCP console URL.
    let locked = apply_update(
        home.path(),
        false,
        OnboardingUpdatePatch {
            provisional_project_id: Some("duduclaw-app".to_string()),
            project_id_input: Some(
                "https://console.cloud.google.com/home/dashboard?project=duduclaw-app-482913&authuser=0"
                    .to_string(),
            ),
            include_chat_api: Some(true),
            advance: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        locked.state.locked_project_id.as_deref(),
        Some("duduclaw-app-482913")
    );
    assert_eq!(locked.state.step, state::OnboardingStep::Apis);
    let enable_url = locked.step_urls.enable_apis.as_deref().unwrap();
    assert!(enable_url.starts_with("https://console.cloud.google.com/apis/enableflow?"));
    assert!(enable_url.contains("project=duduclaw-app-482913"));
    assert!(enable_url.contains("hl=en"));
    assert!(enable_url.contains("chat.googleapis.com"));
    assert!(enable_url.contains("gmail.googleapis.com"));
    assert!(
        locked
            .step_urls
            .client_create
            .as_deref()
            .unwrap()
            .contains("hl=en")
    );

    // Advance Apis -> Branding -> skips Links & Publish directly to Client!
    let at_branding = apply_update(
        home.path(),
        false,
        OnboardingUpdatePatch {
            advance: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(at_branding.state.step, state::OnboardingStep::Branding);

    let at_client = apply_update(
        home.path(),
        false,
        OnboardingUpdatePatch {
            advance: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(at_client.state.step, state::OnboardingStep::Client);

    // Switching mode preserves step and locked_project_id.
    let switched = apply_update(
        home.path(),
        false,
        OnboardingUpdatePatch {
            mode: Some(state::OnboardingMode::SideBySide),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(switched.state.step, state::OnboardingStep::Client);
    assert_eq!(
        switched.state.locked_project_id.as_deref(),
        Some("duduclaw-app-482913")
    );

    // Simulated restart: inspect reads persisted file from disk.
    let reloaded = inspect(home.path(), false).unwrap();
    assert!(reloaded.resumable);
    assert_eq!(reloaded.state.step, state::OnboardingStep::Client);
    assert_eq!(
        reloaded.state.locked_project_id.as_deref(),
        Some("duduclaw-app-482913")
    );

    // Clear project lock recovers to Project step.
    let cleared = apply_update(
        home.path(),
        false,
        OnboardingUpdatePatch {
            clear_project_lock: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(cleared.state.locked_project_id.is_none());
    assert_eq!(cleared.state.step, state::OnboardingStep::Project);
}

#[test]
fn personal_gmail_path_includes_links_publish_and_two_strike_handoff() {
    let home = temp_home("[gateway]\nport = 18889\n");

    let s = apply_update(
        home.path(),
        true,
        OnboardingUpdatePatch {
            target_email: Some("user@gmail.com".to_string()),
            project_id_input: Some("my-personal-123456".to_string()),
            step: Some(state::OnboardingStep::Branding),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(s.state.account_type, state::AccountType::Personal);
    assert_eq!(s.state.mode, state::OnboardingMode::Assist);

    let next_links = apply_update(
        home.path(),
        true,
        OnboardingUpdatePatch {
            advance: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(next_links.state.step, state::OnboardingStep::Links);

    // 1st failure stays in Assist mode.
    let strike1 = apply_update(
        home.path(),
        true,
        OnboardingUpdatePatch {
            record_step_failure: Some(StepFailureInput {
                step: state::OnboardingStep::Links,
                diagnostic_code: "gcp_selector_mismatch".to_string(),
            }),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(strike1.state.mode, state::OnboardingMode::Assist);
    assert!(!strike1.recovery.two_strike_handoff_recommended);
    assert!(strike1.recovery.handoff_target_mode.is_none());
    assert!(strike1.recovery.auto_handoff_triggered_at.is_none());

    // 2nd consecutive failure automatically hands off Assist -> SideBySide and
    // keeps handoff visibility in recovery hints until cleared or advanced.
    let strike2 = apply_update(
        home.path(),
        true,
        OnboardingUpdatePatch {
            record_step_failure: Some(StepFailureInput {
                step: state::OnboardingStep::Links,
                diagnostic_code: "gcp_selector_mismatch".to_string(),
            }),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(strike2.state.mode, state::OnboardingMode::SideBySide);
    assert!(strike2.recovery.two_strike_handoff_recommended);
    assert_eq!(
        strike2.recovery.handoff_target_mode,
        Some(state::OnboardingMode::SideBySide)
    );
    assert!(strike2.recovery.auto_handoff_triggered_at.is_some());
    assert_eq!(
        strike2.state.auto_handoff_triggered_at,
        strike2.recovery.auto_handoff_triggered_at
    );

    // Clearing the current step's failure resets the auto-handoff banner flag.
    let cleared = apply_update(
        home.path(),
        true,
        OnboardingUpdatePatch {
            clear_step_failure: Some(state::OnboardingStep::Links),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!cleared.recovery.two_strike_handoff_recommended);
    assert!(cleared.recovery.auto_handoff_triggered_at.is_none());
    assert!(cleared.state.auto_handoff_triggered_at.is_none());
}

#[test]
fn extract_project_id_rejects_evil_host_and_invalid_formats() {
    assert_eq!(
        state::extract_project_id_from_input("duduclaw-app-482913").unwrap(),
        "duduclaw-app-482913"
    );
    assert!(
        state::extract_project_id_from_input(
            "https://evil.example.com/?project=duduclaw-app-482913"
        )
        .is_err()
    );
    assert!(state::extract_project_id_from_input("Bad_Upper").is_err());
    assert!(state::extract_project_id_from_input("abc").is_err());
    assert!(state::extract_project_id_from_input("ends-with-dash-").is_err());
}

#[tokio::test]
async fn client_json_import_zero_exposure_decoupled_and_encrypted() {
    let home = temp_home("[gateway]\nport = 18889\n");
    let raw = web_client_json(
        &[
            "http://localhost:18889/api/mcp/oauth/callback",
            "http://localhost:18889/api/me/google/callback",
            "http://localhost:18889/api/login/google/callback",
        ],
        Some("duduclaw-prod-998877"),
    );

    let outcome = client_import::import_google_client_json(
        home.path(),
        raw.as_bytes(),
        true,
        true,
        "admin-1",
        "admin@example.test",
    )
    .await
    .unwrap();

    assert!(outcome.client_imported);
    assert_eq!(outcome.client_type, state::ImportedClientType::Web);
    assert_eq!(outcome.client_secret_masked, "••••9999");
    assert!(outcome.missing_recommended_uris.is_empty());

    // Zero-Exposure canary check across response, inspect, onboarding state, and client file.
    let canary = canary_secret();
    let outcome_str = serde_json::to_string(&outcome).unwrap();
    assert!(!outcome_str.contains(&canary));

    let snap = inspect(home.path(), true).unwrap();
    let snap_str = serde_json::to_string(&snap).unwrap();
    assert!(!snap_str.contains(&canary));

    // Decoupled truth: client is configured, but NO account is connected yet!
    assert!(snap.client_status.configured);
    assert!(snap.client_status.has_secret);
    assert!(!snap.connection_status.connected);
    assert_eq!(snap.state.step, state::OnboardingStep::Connect);
    assert_eq!(snap.preflight.recommended_path, RecommendedPath::CompleteConnect);
    assert_eq!(
        snap.state.locked_project_id.as_deref(),
        Some("duduclaw-prod-998877")
    );

    // Cannot mark onboarding Done until an actual account is connected.
    let done_err = apply_update(
        home.path(),
        true,
        OnboardingUpdatePatch {
            step: Some(state::OnboardingStep::Done),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(done_err.contains("授權"));

    // Verify encrypted on disk (`enc:v1:`) and zero plaintext secret in any JSON file.
    let state_raw = std::fs::read_to_string(state::state_path(home.path())).unwrap();
    assert!(!state_raw.contains(&canary));
    let client_file_raw =
        std::fs::read_to_string(home.path().join(crate::mcp_oauth::CLIENT_CONFIG_FILE)).unwrap();
    assert!(!client_file_raw.contains(&canary));
    assert!(client_file_raw.contains("enc:v1:"));
}

#[test]
fn client_json_validation_supports_installed_in_personal_and_rejects_in_enterprise() {
    let local_home = temp_home("[gateway]\nport = 18889\n");
    let installed_raw = installed_client_json(&["http://localhost"]);

    let personal_plan = redirect_uris::build_plan(local_home.path(), true);
    let ok = client_import::validate_imported_google_client_json(
        installed_raw.as_bytes(),
        &personal_plan,
        true,
        true,
    )
    .unwrap();
    assert_eq!(ok.client_type, state::ImportedClientType::Installed);
    assert!(ok.warnings.iter().any(|w| w.code == "installed_client_local_only"));

    // Enterprise MUST reject `installed` and require `web`.
    let ent_plan = redirect_uris::build_plan(local_home.path(), false);
    let err = client_import::validate_imported_google_client_json(
        installed_raw.as_bytes(),
        &ent_plan,
        false,
        true,
    )
    .err()
    .expect("enterprise must reject installed client");
    assert_eq!(err.code, "installed_client_requires_web");

    // Non-loopback public_url even in Personal MUST reject `installed`.
    let public_home = temp_home("[dashboard]\npublic_url = \"https://my.example.com\"\n");
    let public_plan = redirect_uris::build_plan(public_home.path(), true);
    let err = client_import::validate_imported_google_client_json(
        installed_raw.as_bytes(),
        &public_plan,
        true,
        true,
    )
    .err()
    .expect("public_url must reject installed client");
    assert_eq!(err.code, "installed_client_requires_web");
}

#[tokio::test]
async fn client_json_import_rejects_adversarial_inputs_and_revoke_lock() {
    let home = temp_home("[dashboard]\npublic_url = \"https://corp.example.com\"\n");
    let plan = redirect_uris::build_plan(home.path(), false);

    // 1. Oversized > 64 KiB.
    let huge = vec![b' '; client_import::MAX_CLIENT_JSON_BYTES + 1];
    assert_eq!(
        client_import::validate_imported_google_client_json(&huge, &plan, false, true)
            .err()
            .unwrap()
            .code,
        "file_too_large"
    );

    // 2. Service account JSON rejected with explicit guidance.
    let sa_json = json!({
        "type": "service_account",
        "project_id": "demo-123456",
        "private_key": "synthetic-test-key-placeholder",
        "client_email": "bot@demo-123456.iam.gserviceaccount.com"
    })
    .to_string();
    assert_eq!(
        client_import::validate_imported_google_client_json(sa_json.as_bytes(), &plan, false, true)
            .err()
            .unwrap()
            .code,
        "service_account_json"
    );

    // 3. Evil token_uri rejected (SSRF / credential theft prevention).
    let canary = canary_secret();
    let evil_token = json!({
        "web": {
            "client_id": "123.apps.googleusercontent.com",
            "client_secret": canary,
            "auth_uri": "https://accounts.google.com/o/oauth2/auth",
            "token_uri": "https://evil.example/token",
            "redirect_uris": [
                "https://corp.example.com/api/mcp/oauth/callback",
                "https://corp.example.com/api/me/google/callback",
                "https://corp.example.com/api/login/google/callback",
            ]
        }
    })
    .to_string();
    let err = client_import::validate_imported_google_client_json(
        evil_token.as_bytes(),
        &plan,
        false,
        true,
    )
    .err()
    .unwrap();
    assert_eq!(err.code, "invalid_token_uri");
    assert!(!err.message.contains(&canary));

    // 4. Enterprise missing `/api/me/google/callback` and `/api/login/google/callback`.
    let partial_web = web_client_json(&["https://corp.example.com/api/mcp/oauth/callback"], None);
    let missing_err = client_import::validate_imported_google_client_json(
        partial_web.as_bytes(),
        &plan,
        false,
        true,
    )
    .err()
    .unwrap();
    assert_eq!(missing_err.code, "missing_redirect_uris");
    assert_eq!(missing_err.missing_required_uris.len(), 2);

    // 4b. Bare `.apps.googleusercontent.com` client_id rejected.
    let bare_client_id = json!({
        "web": {
            "client_id": ".apps.googleusercontent.com",
            "client_secret": canary,
            "auth_uri": "https://accounts.google.com/o/oauth2/auth",
            "token_uri": "https://oauth2.googleapis.com/token",
            "redirect_uris": [
                "https://corp.example.com/api/mcp/oauth/callback",
                "https://corp.example.com/api/me/google/callback",
                "https://corp.example.com/api/login/google/callback",
            ]
        }
    })
    .to_string();
    assert_eq!(
        client_import::validate_imported_google_client_json(
            bare_client_id.as_bytes(),
            &plan,
            false,
            true,
        )
        .err()
        .unwrap()
        .code,
        "invalid_client_id"
    );

    // 4c. client_secret containing whitespace rejected without echoing secret.
    let spaced_secret = format!(" {} ", canary);
    let ws_secret_json = json!({
        "web": {
            "client_id": "1234567890-abcdef.apps.googleusercontent.com",
            "client_secret": spaced_secret,
            "auth_uri": "https://accounts.google.com/o/oauth2/auth",
            "token_uri": "https://oauth2.googleapis.com/token",
            "redirect_uris": [
                "https://corp.example.com/api/mcp/oauth/callback",
                "https://corp.example.com/api/me/google/callback",
                "https://corp.example.com/api/login/google/callback",
            ]
        }
    })
    .to_string();
    let ws_secret_err = client_import::validate_imported_google_client_json(
        ws_secret_json.as_bytes(),
        &plan,
        false,
        true,
    )
    .err()
    .unwrap();
    assert_eq!(ws_secret_err.code, "invalid_client_secret");
    assert!(!ws_secret_err.message.contains(&canary));

    // 4d. Redirect URI with query string rejected.
    let query_redirect_json = web_client_json(
        &[
            "https://corp.example.com/api/mcp/oauth/callback?extra=1",
            "https://corp.example.com/api/me/google/callback",
            "https://corp.example.com/api/login/google/callback",
        ],
        None,
    );
    assert_eq!(
        client_import::validate_imported_google_client_json(
            query_redirect_json.as_bytes(),
            &plan,
            false,
            true,
        )
        .err()
        .unwrap()
        .code,
        "invalid_redirect_uris"
    );

    // 4e. Corrupt onboarding state file fails closed BEFORE storing client credentials.
    let full_web = web_client_json(
        &[
            "https://corp.example.com/api/mcp/oauth/callback",
            "https://corp.example.com/api/me/google/callback",
            "https://corp.example.com/api/login/google/callback",
        ],
        None,
    );
    std::fs::write(state::state_path(home.path()), "{corrupt-json").unwrap();
    let corrupt_err = client_import::import_google_client_json(
        home.path(),
        full_web.as_bytes(),
        false,
        true,
        "admin-1",
        "admin@example.test",
    )
    .await
    .err()
    .unwrap();
    assert_eq!(corrupt_err.code, "onboarding_state_corrupt");
    assert!(crate::mcp_oauth::get_client_config(home.path(), "google").is_none());
    std::fs::remove_file(state::state_path(home.path())).unwrap();

    // 5. Uncertain revoke lock fails closed on import.
    std::fs::create_dir_all(home.path().join("locks")).unwrap();
    std::fs::write(
        home.path().join("locks/google-grant-revoke-uncertain.json"),
        "{}",
    )
    .unwrap();
    let lock_err = client_import::import_google_client_json(
        home.path(),
        full_web.as_bytes(),
        false,
        true,
        "admin-1",
        "admin@example.test",
    )
    .await
    .err()
    .unwrap();
    assert_eq!(lock_err.code, "revoke_uncertain_locked");
    let snap = inspect(home.path(), false).unwrap();
    assert_eq!(snap.preflight.recommended_path, RecommendedPath::ResolveRevokeLock);
}

#[tokio::test]
async fn personal_multi_account_reuses_existing_app_and_keeps_legacy_compat() {
    let home = temp_home("[gateway]\nport = 18889\n\n[integrations]\ngoogle_workspace = false\n");

    // 1. Import single Google OAuth App.
    let raw = web_client_json(&["http://localhost:18889/api/mcp/oauth/callback"], None);
    client_import::import_google_client_json(
        home.path(),
        raw.as_bytes(),
        true,
        true,
        "admin-1",
        "admin@example.test",
    )
    .await
    .unwrap();

    // 2. Seed a legacy single-slot token in `mcp-oauth-tokens.json` with valid
    //    `google_home` control metadata (required by `home_store::google_public_visible`).
    let google_home = crate::mcp_oauth::google_home_test_fixture::current_control("admin-1");
    let before_source_gen = google_home["source_generation"]
        .as_str()
        .unwrap()
        .to_string();
    let before_logical_epoch = google_home["credential"]["logical_epoch"]
        .as_u64()
        .unwrap();
    let legacy_row = json!([{
        "provider_id": "google",
        "access_token": "legacy-access-token",
        "refresh_token": "legacy-refresh-token",
        "expires_at": (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
        "scopes": crate::google_workspace::REQUIRED_SCOPES,
        "google_home": google_home,
    }]);
    std::fs::write(
        home.path().join(crate::mcp_oauth::TOKEN_FILE),
        serde_json::to_vec_pretty(&legacy_row).unwrap(),
    )
    .unwrap();

    // 3. Pre-flight detects existing usable App + connected legacy account -> ReuseConnect!
    let snap = inspect(home.path(), true).unwrap();
    assert!(snap.preflight.can_reuse_existing_app);
    assert_eq!(snap.preflight.recommended_path, RecommendedPath::ReuseConnect);
    assert!(snap.connection_status.connected);
    assert_eq!(snap.connection_status.connected_account_count, 1);
    assert_eq!(
        snap.connection_status.connected_accounts[0].account_id,
        personal_accounts::LEGACY_HOME_ACCOUNT_ID
    );
    assert!(snap.connection_status.connected_accounts[0].is_default);

    // 4. Add a 2nd account reusing the SAME App via mock Google OAuth server.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = axum::Router::new()
        .route(
            "/oauth2.googleapis.com/token",
            axum::routing::post(|| async {
                axum::Json(json!({
                    "access_token": "mock-access-second",
                    "refresh_token": "mock-refresh-second",
                    "token_type": "Bearer",
                    "expires_in": 3600,
                    "scope": "openid email https://www.googleapis.com/auth/gmail.readonly"
                }))
            }),
        )
        .route(
            "/openidconnect.googleapis.com/v1/userinfo",
            axum::routing::get(|| async {
                axum::Json(json!({
                    "sub": "sub-second-999",
                    "email": "second@gmail.com",
                    "email_verified": true
                }))
            }),
        );
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let started = personal_accounts::start_connect(
        home.path(),
        "admin-1",
        true,
        Some("second@gmail.com"),
        false,
        Some("sales_agent"),
    )
    .await
    .unwrap();
    assert_eq!(started["reusing_existing_app"], true);
    let auth_url = started["authorization_url"].as_str().unwrap();
    assert!(auth_url.contains("login_hint=second%40gmail.com"));
    assert!(auth_url.contains("authuser=second%40gmail.com"));
    assert!(auth_url.contains("%2Fapi%2Fmcp%2Foauth%2Fcallback"));
    let state_param = started["state"].as_str().unwrap();

    let base = format!("http://{addr}");
    let cb_result = crate::google_personal::oauth::TEST_ENDPOINT_BASE
        .scope(base, async {
            personal_accounts::try_complete_callback(
                home.path(),
                &format!("state={state_param}&code=mock-auth-code"),
                |actor| actor == "admin-1",
            )
            .await
        })
        .await;
    server.abort();
    assert!(matches!(cb_result, Some(Ok(ref p)) if p == "google"));

    // HOLD-2 invariant: Personal multi-account callback must NOT flip
    // `[integrations] google_workspace = false` or rotate the Home source
    // generation / logical epoch in `mcp-oauth-tokens.json`.
    assert!(!crate::google_workspace::integration_enabled(home.path()));
    let tokens_after: Value = serde_json::from_slice(
        &std::fs::read(home.path().join(crate::mcp_oauth::TOKEN_FILE)).unwrap(),
    )
    .unwrap();
    assert_eq!(
        tokens_after[0]["google_home"]["source_generation"].as_str(),
        Some(before_source_gen.as_str())
    );
    assert_eq!(
        tokens_after[0]["google_home"]["credential"]["logical_epoch"].as_u64(),
        Some(before_logical_epoch)
    );

    // Verify 2 accounts now coexist, secrets encrypted on disk, agent bound!
    let view = personal_accounts::list_view(home.path(), true).unwrap();
    assert_eq!(view.accounts.len(), 2);
    assert_eq!(
        view.agent_bindings.get("sales_agent").map(String::as_str),
        Some("sub:sub-second-999")
    );
    let vault_disk = std::fs::read_to_string(personal_accounts::store_path(home.path())).unwrap();
    assert!(!vault_disk.contains("mock-access-second"));
    assert!(!vault_disk.contains("mock-refresh-second"));
    assert!(vault_disk.contains("enc:v1:"));

    // Switch default to 2nd account, then remove it (requires confirm=true).
    personal_accounts::set_default(home.path(), "sub:sub-second-999").unwrap();
    let after_default = personal_accounts::list_view(home.path(), true).unwrap();
    assert_eq!(
        after_default.default_account_id.as_deref(),
        Some("sub:sub-second-999")
    );
    assert!(personal_accounts::remove_account(home.path(), "sub:sub-second-999", false).is_err());
    personal_accounts::remove_account(home.path(), "sub:sub-second-999", true).unwrap();
    let after_remove = personal_accounts::list_view(home.path(), true).unwrap();
    assert_eq!(after_remove.accounts.len(), 1);
    assert_eq!(
        after_remove.default_account_id.as_deref(),
        Some(personal_accounts::LEGACY_HOME_ACCOUNT_ID)
    );
}

#[tokio::test]
async fn rpc_gates_enforce_admin_role_and_fail_closed_for_unknown_methods() {
    let home = temp_home("[gateway]\nport = 18889\n");
    let db = Arc::new(UserDb::new(&home.path().join("users.db")).unwrap());
    let admin = db
        .create_user("admin@test.invalid", "Admin", "pw-123456", UserRole::Admin)
        .unwrap();
    let emp = db
        .create_user("emp@test.invalid", "Emp", "pw-123456", UserRole::Employee)
        .unwrap();
    let admin_ctx = db.live_user_context(&admin.id).unwrap().unwrap();
    let emp_ctx = db.live_user_context(&emp.id).unwrap().unwrap();

    let handler = MethodHandler::new(home.path().to_path_buf()).await;
    handler
        .set_user_db(
            db,
            Arc::new(JwtConfig::new(b"test-secret-at-least-32-bytes-long!!")),
        )
        .await;
    handler
        .set_test_edition(Some(duduclaw_core::EditionProfile::Personal))
        .await;

    // Non-admin refused.
    for method in [
        "google.onboarding.inspect",
        "google.onboarding.update",
        "google.client.import_json",
        "google.personal_accounts.list",
    ] {
        let err = err_payload(handler.handle(method, json!({}), &emp_ctx).await);
        assert_eq!(err["code"], "admin_required", "{method}");
    }

    // Unknown methods inside reserved namespaces fail closed.
    for unknown in [
        "google.onboarding.future_op",
        "google.client.delete_all",
        "google.personal_accounts.steal",
    ] {
        let err = err_payload(handler.handle(unknown, json!({}), &admin_ctx).await);
        assert_eq!(err["code"], "unknown_method", "{unknown}");
    }

    // Admin base64 JSON import via RPC succeeds without leaking secret.
    let raw = web_client_json(&["http://localhost:18889/api/mcp/oauth/callback"], None);
    let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, raw.as_bytes());
    let resp = ok_payload(
        handler
            .handle(
                "google.client.import_json",
                json!({ "json_base64": b64 }),
                &admin_ctx,
            )
            .await,
    );
    assert_eq!(resp["client_imported"], true);
    assert_eq!(resp["connected"], false);
    assert_eq!(resp["next_step"], "connect");
    assert_eq!(resp["client_secret_masked"], "••••9999");
    assert!(!resp.to_string().contains(&canary_secret()));
}

#[tokio::test]
async fn enterprise_home_connect_start_uses_home_lifecycle_and_keeps_personal_namespace_forbidden()
{
    let home = temp_home("[gateway]\nport = 18889\n");
    let db = Arc::new(UserDb::new(&home.path().join("users.db")).unwrap());
    let admin = db
        .create_user("admin@corp.invalid", "Admin", "pw-123456", UserRole::Admin)
        .unwrap();
    let admin_ctx = db.live_user_context(&admin.id).unwrap().unwrap();

    let handler = MethodHandler::new(home.path().to_path_buf()).await;
    handler
        .set_user_db(
            db,
            Arc::new(JwtConfig::new(b"test-secret-at-least-32-bytes-long!!")),
        )
        .await;
    handler
        .set_test_edition(Some(duduclaw_core::EditionProfile::Enterprise))
        .await;

    // Import Enterprise web OAuth client covering all 3 callbacks.
    let raw = web_client_json(
        &[
            "http://localhost:18889/api/mcp/oauth/callback",
            "http://localhost:18889/api/me/google/callback",
            "http://localhost:18889/api/login/google/callback",
        ],
        Some("corp-google-123456"),
    );
    let imported = ok_payload(
        handler
            .handle(
                "google.client.import_json",
                json!({ "json_content": raw, "allow_installed": false }),
                &admin_ctx,
            )
            .await,
    );
    assert_eq!(imported["client_imported"], true);

    // Personal multi-account connect_start remains strictly forbidden in Enterprise.
    let personal_err = err_payload(
        handler
            .handle(
                "google.personal_accounts.connect_start",
                json!({ "acknowledge_google_data": true }),
                &admin_ctx,
            )
            .await,
    );
    assert_eq!(personal_err["code"], "personal_edition_only");

    // Home connect_start requires explicit Google data consent acknowledgement.
    let consent_err = err_payload(
        handler
            .handle("google.onboarding.connect_start", json!({}), &admin_ctx)
            .await,
    );
    assert_eq!(consent_err["code"], "google_data_consent_required");

    // Authenticated Home connect_start succeeds via home_lifecycle and normalizes login_hint.
    let started = ok_payload(
        handler
            .handle(
                "google.onboarding.connect_start",
                json!({
                    "acknowledge_google_data": true,
                    "login_hint": "Admin@Corp.Example"
                }),
                &admin_ctx,
            )
            .await,
    );
    let auth_url = started["authorization_url"].as_str().unwrap();
    assert_eq!(started["auth_url"].as_str(), Some(auth_url));
    assert!(auth_url.contains("login_hint=admin%40corp.example"));
    assert!(auth_url.contains("%2Fapi%2Fmcp%2Foauth%2Fcallback"));
    assert_eq!(started["flow"], "home_oauth");
    assert_eq!(started["edition"], "enterprise");
    assert_eq!(
        started["redirect_uri"],
        "http://localhost:18889/api/mcp/oauth/callback"
    );
    assert!(!started["state"].as_str().unwrap_or("").is_empty());

    // Uncertain revoke lock fails closed on Home connect_start.
    std::fs::create_dir_all(home.path().join("locks")).unwrap();
    std::fs::write(
        home.path().join("locks/google-grant-revoke-uncertain.json"),
        "{}",
    )
    .unwrap();
    let locked_err = err_payload(
        handler
            .handle(
                "google.onboarding.connect_start",
                json!({ "acknowledge_google_data": true }),
                &admin_ctx,
            )
            .await,
    );
    assert_eq!(locked_err["code"], "revoke_uncertain_locked");
}
