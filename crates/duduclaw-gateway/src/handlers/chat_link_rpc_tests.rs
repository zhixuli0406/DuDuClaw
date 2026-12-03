use super::*;
use duduclaw_auth::{JwtConfig, chat_link::HandshakeStatus};
use std::sync::Arc;

const PRINCIPAL: &str = "12344821";
const SESSION_A: &str = "00000000-0000-4000-8000-000000000001";
const SESSION_B: &str = "00000000-0000-4000-8000-000000000002";
const METHODS: &[&str] = &[
    "me.chat_link.start", "me.chat_link.status", "me.chat_link.confirm", "me.chat_link.cancel",
    "me.chat_link.reject", "me.chat_link.list", "me.chat_link.remove", "me.chat_link.settings.set",
];

fn ok(frame: &WsFrame) -> bool { matches!(frame, WsFrame::Response { ok: true, .. }) }
fn assert_login_refused(frame: WsFrame) {
    match frame {
        WsFrame::Response { ok: false, error: Some(error), .. } => assert_eq!(error, json!(LOGIN_REQUIRED)),
        _ => panic!("expected dashboard-session refusal"),
    }
}
fn payload(frame: WsFrame) -> Value {
    match frame {
        WsFrame::Response { ok: true, payload: Some(value), .. } => value,
        _ => panic!("expected successful chat-link response"),
    }
}

async fn fixture() -> (tempfile::TempDir, Arc<UserDb>, MethodHandler, UserContext) {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.toml"),
        "[channels]\ntelegram_bot_token = 'fixture-token'\n").unwrap();
    let db = Arc::new(UserDb::new(&home.path().join("users.db")).unwrap());
    let admin = db.create_user("admin@example.test", "Admin", "password-test", UserRole::Admin).unwrap();
    let ctx = db.live_user_context(&admin.id).unwrap().unwrap();
    let handler = MethodHandler::new(home.path().to_path_buf()).await;
    handler.set_user_db(db.clone(), Arc::new(JwtConfig::new(b"test-secret-at-least-32-bytes-long!!"))).await;
    (home, db, handler, ctx)
}

async fn call(handler: &MethodHandler, ctx: &UserContext, session: &str, method: &str, params: Value) -> WsFrame {
    crate::google_personal::DASHBOARD_SESSION.scope(
        Some((ctx.user_id.clone(), session.to_owned())),
        handler.handle_chat_link_rpc(method, params, ctx),
    ).await
}

async fn begin(handler: &MethodHandler, ctx: &UserContext) -> Value {
    payload(call(handler, ctx, SESSION_A, "me.chat_link.start", json!({"channel": "telegram"})).await)
}

fn receive(db: &UserDb, started: &Value) {
    assert_eq!(chat_link::match_code(db, "telegram",
        &chat_link::parse_code(started["code"].as_str().unwrap()).unwrap(),
        PRINCIPAL, "telegram", PRINCIPAL, "<b>王小明</b>", true).unwrap(), chat_link::MatchOutcome::Matched);
}

#[tokio::test]
async fn chat_link_rpc_refuses_member_and_mcp_keys() {
    let (_home, _db, handler, ctx) = fixture().await;
    for method in METHODS {
        let mut member = ctx.clone();
        member.member_key_id = Some("member-key".into());
        assert_login_refused(call(&handler, &member, SESSION_A, method, json!({})).await);
        // Legacy/internal contexts stay forbidden even with an artificial scope.
        assert_login_refused(call(&handler, &UserContext::admin_fallback(), SESSION_A, method, json!({})).await);
        // An individually named context from an in-process/MCP caller has no JWT session.
        assert_login_refused(handler.handle_chat_link_rpc(method, json!({}), &ctx).await);
        assert_eq!(super::super::member_contract::member_key_method(method), None);
    }
    crate::google_personal::DASHBOARD_SESSION.scope(
        Some(("other-user".into(), SESSION_A.into())), async {
            assert!(session_hash(&ctx).is_err());
        },
    ).await;
    assert!(!ok(&handler.handle("me.chat_link.list", json!({}), &UserContext::admin_fallback()).await));
}

#[tokio::test]
async fn chat_link_dispatch_routes_known_and_refuses_unknown_methods() {
    let (_home, _db, handler, ctx) = fixture().await;
    crate::google_personal::DASHBOARD_SESSION.scope(
        Some((ctx.user_id.clone(), SESSION_A.into())), async {
            assert!(ok(&handler.handle("me.chat_link.list", json!({}), &ctx).await));
            assert!(!ok(&handler.handle("me.chat_link.future", json!({}), &ctx).await));
        },
    ).await;
}

#[tokio::test]
async fn chat_link_dispatch_preserves_role_minimums_and_member_policy() {
    for role in [UserRole::Admin, UserRole::Manager, UserRole::Employee] {
        let (_home, db, handler, admin) = fixture().await;
        let ctx = if role == UserRole::Admin {
            admin.clone()
        } else {
            let member = db.create_user("member@example.test", "Member", "test-password", role).unwrap();
            db.live_user_context(&member.id).unwrap().unwrap()
        };
        crate::google_personal::DASHBOARD_SESSION.scope(
            Some((ctx.user_id.clone(), SESSION_A.into())), async {
                let list = payload(handler.handle("me.chat_link.list", json!({}), &ctx).await);
                assert_eq!(list["can_link"], role == UserRole::Admin);
                assert_eq!(list["member_self_linking"]["enabled"], false);
                if role != UserRole::Admin {
                    let refused = handler.handle("me.chat_link.start", json!({"channel":"telegram"}), &ctx).await;
                    match refused {
                        WsFrame::Response { ok: false, error: Some(error), .. } => assert_eq!(error, json!(MEMBER_LINK_OFF)),
                        _ => panic!("expected member-self-link-disabled refusal"),
                    }
                    assert!(chat_link::pending_ids(&db, &ctx.user_id).unwrap().is_empty());
                    assert!(!ok(&handler.handle("me.chat_link.settings.set",
                        json!({"enabled":true,"expected_revision":0,"acknowledge_risk":true}), &ctx).await));
                    assert!(!chat_link::member_policy(&db).unwrap().enabled);
                }
            },
        ).await;
        if role != UserRole::Admin {
            crate::google_personal::DASHBOARD_SESSION.scope(
                Some((admin.user_id.clone(), SESSION_A.into())), async {
                    assert!(ok(&handler.handle("me.chat_link.settings.set",
                        json!({"enabled":true,"expected_revision":0,"acknowledge_risk":true}), &admin).await));
                },
            ).await;
        }
        crate::google_personal::DASHBOARD_SESSION.scope(
            Some((ctx.user_id.clone(), SESSION_A.into())), async {
                for method in ["me.chat_link.cancel", "me.chat_link.reject", "me.chat_link.confirm"] {
                    let started = payload(handler.handle("me.chat_link.start", json!({"channel":"telegram"}), &ctx).await);
                    let params = json!({"handshake_id":started["handshake_id"]});
                    let status = payload(handler.handle("me.chat_link.status", params.clone(), &ctx).await);
                    assert_eq!(status["status"], "waiting");
                    if method != "me.chat_link.cancel" { receive(&db, &started); }
                    assert!(ok(&handler.handle(method, params, &ctx).await), "{role:?} {method}");
                }
                let list = payload(handler.handle("me.chat_link.list", json!({}), &ctx).await);
                assert_eq!(list["can_link"], true);
                assert!(list["identities"].as_array().unwrap().iter()
                    .any(|row| row["channel"] == "telegram" && row["proof_status"] == "self_confirmed"));
                assert!(ok(&handler.handle("me.chat_link.remove",
                    json!({"channel":"telegram","channel_user_id":PRINCIPAL}), &ctx).await));
                assert!(db.approval_proofs(&ctx.user_id).unwrap().is_empty());
                if role == UserRole::Admin {
                    assert!(!chat_link::member_policy(&db).unwrap().enabled);
                    // Revoking the binding invalidates this login, not the policy revision.
                    assert!(!ok(&handler.handle("me.chat_link.settings.set",
                        json!({"enabled":true,"expected_revision":0,"acknowledge_risk":true}), &ctx).await));
                    let renewed = db.live_user_context(&ctx.user_id).unwrap().unwrap();
                    assert_eq!(renewed.credential_epoch, ctx.credential_epoch + 1);
                    assert!(ok(&handler.handle("me.chat_link.settings.set",
                        json!({"enabled":true,"expected_revision":0,"acknowledge_risk":true}), &renewed).await));
                }
            },
        ).await;
    }
}

#[tokio::test]
async fn chat_link_rpc_refuses_stale_role_context() {
    let (_home, db, handler, ctx) = fixture().await;
    for role in [UserRole::Manager, UserRole::Employee] {
        let mut non_admin = ctx.clone();
        non_admin.role = role;
        assert!(!ok(&call(&handler, &non_admin, SESSION_A, "me.chat_link.list", json!({})).await));
    }
    db.update_user(&ctx.user_id, None, Some(UserRole::Employee), None).unwrap();
    assert!(!ok(&call(&handler, &ctx, SESSION_A, "me.chat_link.list", json!({})).await));
}

#[tokio::test]
async fn chat_link_confirm_from_another_session_refused() {
    let (home, db, handler, ctx) = fixture().await;
    let started = begin(&handler, &ctx).await;
    receive(&db, &started);
    let params = json!({"handshake_id": started["handshake_id"]});
    assert!(!ok(&call(&handler, &ctx, SESSION_B, "me.chat_link.confirm", params.clone()).await));
    assert!(db.approval_proofs(&ctx.user_id).unwrap().is_empty());
    assert!(ok(&call(&handler, &ctx, SESSION_A, "me.chat_link.confirm", params).await));
    assert_eq!(db.approval_proofs(&ctx.user_id).unwrap().len(), 1);
    let records = db.query_audit_log(Some(&ctx.user_id), Some("channel_identity_proven"), 10).unwrap();
    assert_eq!(records.len(), 1);
    let audit = std::fs::read_to_string(home.path().join("security_audit.jsonl")).unwrap();
    assert!(audit.contains("channel_identity_proven"));
    assert!(audit.contains("••••4821"));
    assert!(!audit.contains(PRINCIPAL));
    assert!(!audit.contains(SESSION_A));
    assert!(!audit.contains(started["code"].as_str().unwrap()));
}

#[tokio::test]
async fn rejected_match_writes_audit() {
    let (home, db, handler, ctx) = fixture().await;
    let started = begin(&handler, &ctx).await;
    receive(&db, &started);
    let params = json!({"handshake_id": started["handshake_id"]});
    assert!(ok(&call(&handler, &ctx, SESSION_A, "me.chat_link.reject", params.clone()).await));
    assert!(!ok(&call(&handler, &ctx, SESSION_A, "me.chat_link.reject", params.clone()).await));
    assert!(!ok(&call(&handler, &ctx, SESSION_A, "me.chat_link.confirm", params).await));
    assert_eq!(chat_link::status(&db, &ctx.user_id, started["handshake_id"].as_str().unwrap())
        .unwrap().unwrap().status, HandshakeStatus::Rejected);
    let records = db.query_audit_log(Some(&ctx.user_id), Some("channel_link_rejected"), 10).unwrap();
    assert_eq!(records.len(), 1);
    let detail: Value = serde_json::from_str(records[0].detail.as_deref().unwrap()).unwrap();
    assert_eq!(detail["user_id"], ctx.user_id);
    assert_eq!(detail["channel"], "telegram");
    assert_eq!(detail["masked_principal"], "••••4821");
    assert_eq!(detail["account"], "telegram");
    let audit = std::fs::read_to_string(home.path().join("security_audit.jsonl")).unwrap();
    assert_eq!(audit.lines().filter(|line| line.contains("channel_link_rejected")).count(), 1);
    assert!(!audit.contains(PRINCIPAL));
    assert!(!audit.contains(started["code"].as_str().unwrap()));
    assert!(db.approval_proofs(&ctx.user_id).unwrap().is_empty());
}

#[tokio::test]
async fn chat_link_start_refuses_without_configured_bot() {
    let (home, db, handler, ctx) = fixture().await;
    std::fs::write(home.path().join("config.toml"), "[channels]\n").unwrap();
    for channel in chat_link::CHANNELS {
        assert!(!ok(&call(&handler, &ctx, SESSION_A, "me.chat_link.start", json!({"channel": channel})).await));
    }
    assert!(chat_link::pending_ids(&db, &ctx.user_id).unwrap().is_empty());
}

#[tokio::test]
async fn another_users_handshake_is_not_visible() {
    let (_home, db, handler, ctx) = fixture().await;
    let other = db.create_user("other@example.test", "Other", "password-test", UserRole::Admin).unwrap();
    let other = db.live_user_context(&other.id).unwrap().unwrap();
    let started = begin(&handler, &ctx).await;
    for method in ["me.chat_link.status", "me.chat_link.confirm", "me.chat_link.cancel", "me.chat_link.reject"] {
        assert!(!ok(&call(&handler, &other, SESSION_A, method,
            json!({"handshake_id": started["handshake_id"]})).await));
    }
    let own = payload(call(&handler, &other, SESSION_A, "me.chat_link.list", json!({})).await);
    assert_eq!(own["handshakes"], json!([]));
    assert_eq!(chat_link::status(&db, &ctx.user_id, started["handshake_id"].as_str().unwrap())
        .unwrap().unwrap().status, HandshakeStatus::Waiting);
}

#[tokio::test]
async fn chat_link_status_list_and_remove_keep_owner_scope() {
    let (_home, db, handler, ctx) = fixture().await;
    let started = begin(&handler, &ctx).await;
    receive(&db, &started);
    let params = json!({"handshake_id": started["handshake_id"]});
    let status = payload(call(&handler, &ctx, SESSION_A, "me.chat_link.status", params.clone()).await);
    assert_eq!(status["status"], "matched");
    assert_eq!(status["display_name"], "<b>王小明</b>");
    assert_eq!(status["masked_target"], "••••4821");
    for key in ["code", "code_digest", "session_hash", "matched_principal", "matched_dm", "matched_account"] {
        assert!(status.get(key).is_none(), "{key}");
    }
    let listing = payload(call(&handler, &ctx, SESSION_A, "me.chat_link.list", json!({})).await);
    assert_eq!(listing["handshakes"], json!([status]));
    assert!(ok(&call(&handler, &ctx, SESSION_A, "me.chat_link.confirm", params).await));
    db.bind_channel_identity(&ctx.user_id, "googlechat", "users/12", false).unwrap();
    let listing = payload(call(&handler, &ctx, SESSION_A, "me.chat_link.list", json!({})).await);
    let identities = listing["identities"].as_array().unwrap();
    assert!(identities.iter().any(|row| row["channel"] == "telegram" && row["proof_status"] == "self_confirmed"));
    assert!(identities.iter().any(|row| row["channel"] == "googlechat" && row["proof_status"] == "admin_prefilled"));
    let other = db.create_user("other@example.test", "Other", "password-test", UserRole::Admin).unwrap();
    let other = db.live_user_context(&other.id).unwrap().unwrap();
    let remove = json!({"channel": "telegram", "channel_user_id": PRINCIPAL});
    assert!(!ok(&call(&handler, &other, SESSION_A, "me.chat_link.remove", remove.clone()).await));
    let generation = db.live_user_context(&ctx.user_id).unwrap().unwrap().acl_generation;
    assert_eq!(payload(call(&handler, &ctx, SESSION_A, "me.chat_link.remove", remove.clone()).await),
        json!({"revoked": true}));
    let repeat = call(&handler, &ctx, SESSION_A, "me.chat_link.remove", remove).await;
    assert!(!ok(&repeat));
    assert!(serde_json::to_string(&repeat).unwrap().contains(LOGIN_REQUIRED));
    let ctx = db.live_user_context(&ctx.user_id).unwrap().unwrap();
    let rows = db.channel_identities_for_user(&ctx.user_id).unwrap();
    assert!(!rows.iter().any(|row| row.channel == "telegram" && row.channel_user_id == PRINCIPAL));
    assert_eq!(db.find_verified_user_id_by_channel("telegram", PRINCIPAL).unwrap(), None);
    let unproven = call(&handler, &ctx, SESSION_A, "me.chat_link.remove",
        json!({"channel": "googlechat", "channel_user_id": "users/12"})).await;
    assert!(!ok(&unproven));
    assert!(serde_json::to_string(&unproven).unwrap().contains(NOT_FOUND));
    assert!(db.approval_proofs(&ctx.user_id).unwrap().is_empty());
    assert!(db.live_user_context(&ctx.user_id).unwrap().unwrap().acl_generation > generation);
    let audit = db.query_audit_log(Some(&ctx.user_id), Some("channel_identity_proof_revoked"), 10).unwrap();
    assert_eq!(audit.len(), 1);
    let detail: Value = serde_json::from_str(audit[0].detail.as_deref().unwrap()).unwrap();
    assert_eq!(detail["user_id"], ctx.user_id);
    assert_eq!(detail["channel"], "telegram");
    assert_eq!(detail["masked_principal"], otp::mask_target(PRINCIPAL));
    assert_eq!(detail["account"], "telegram");
    assert!(!audit[0].detail.as_deref().unwrap().contains(PRINCIPAL));
    assert!(db.query_audit_log(Some(&ctx.user_id), Some("channel_identity_unbound"), 10).unwrap().is_empty());
}

#[tokio::test]
async fn chat_link_cancel_and_unmatched_reject_do_not_report_stolen_match() {
    let (_home, db, handler, ctx) = fixture().await;
    for method in ["me.chat_link.cancel", "me.chat_link.reject"] {
        let started = begin(&handler, &ctx).await;
        assert!(ok(&call(&handler, &ctx, SESSION_A, method,
            json!({"handshake_id": started["handshake_id"]})).await));
    }
    assert!(db.query_audit_log(Some(&ctx.user_id), Some("channel_link_rejected"), 10).unwrap().is_empty());
}

#[test]
fn chat_link_methods_and_inputs_are_explicit() {
    for method in METHODS {
        assert_eq!(minimum_role(method), Some(if *method == "me.chat_link.settings.set" { UserRole::Admin } else { UserRole::Employee }));
        assert!(!super::super::is_enterprise_only_method(method));
    }
    assert_eq!(minimum_role("me.chat_link.future"), None);
    for (method, params) in [
        ("me.chat_link.future", json!({})),
        ("me.chat_link.start", json!({"channel": "Telegram"})),
        ("me.chat_link.start", json!({"channel": "telegram", "user_id": "other"})),
        ("me.chat_link.confirm", json!({"handshake_id": SESSION_A, "session_hash": "forged"})),
        ("me.chat_link.confirm", json!({"handshake_id": "not-a-uuid"})),
        ("me.chat_link.status", json!({"handshake_id": "x".repeat(500)})),
        ("me.chat_link.list", json!({"user_id": "other"})),
        ("me.chat_link.list", json!([])),
        ("me.chat_link.settings.set", json!({"enabled":true,"expected_revision":0,"enabled_by":"forged"})),
        ("me.chat_link.settings.set", json!({"enabled":"true","expected_revision":0})),
        ("me.chat_link.settings.set", json!({"enabled":true,"expected_revision":-1})),
        ("me.chat_link.settings.set", json!({"enabled":true,"expected_revision":0,"acknowledge_risk":null})),
        ("me.chat_link.remove", json!({"channel": "telegram", "channel_user_id": "x".repeat(513)})),
        ("me.chat_link.remove", json!({"channel": "telegram", "channel_user_id": "123\n456"})),
    ] {
        assert!(request(method, &params).is_err());
    }
}

#[test]
fn chat_link_targets_only_list_configured_http_apps_and_cached_names() {
    let home = tempfile::tempdir().unwrap();
    let shared = "[channels]\ngooglechat_project_number = '123456789'\ngooglechat_service_account_json_enc = 'encrypted'\n";
    std::fs::write(home.path().join("config.toml"), shared).unwrap();
    assert_eq!(targets(home.path(), "googlechat", &[]).unwrap().len(), 1);
    std::fs::write(home.path().join("config.toml"), format!("{shared}googlechat_connection = 'pubsub'\n")).unwrap();
    assert!(targets(home.path(), "googlechat", &[]).is_err());
    let agent = "p9-chat-link-fixture";
    let dir = home.path().join("agents").join(agent);
    std::fs::create_dir_all(&dir).unwrap();
    let config = "[channels.telegram]\nbot_token_enc = 'encrypted'\n[channels.googlechat]\nproject_number = '987654321'\nservice_account_json_enc = 'encrypted'\n";
    std::fs::write(dir.join("agent.toml"), config).unwrap();
    let label = crate::agent_channels::label("telegram", agent);
    crate::agent_channels::identity::set(&label, "fixture_bot");
    let agents = vec![agent.to_owned()];
    let tg = targets(home.path(), "telegram", &agents).unwrap();
    assert_eq!(tg[0]["bot_username"], "fixture_bot");
    assert_eq!(tg[0]["account"], label);
    assert_eq!(tg[0]["agent_id"], agent);
    assert_eq!(targets(home.path(), "googlechat", &agents).unwrap()[0]["account"],
        crate::agent_channels::label("googlechat", agent));
    std::fs::write(dir.join("agent.toml"), format!("{config}connection = 'pubsub'\n")).unwrap();
    assert!(targets(home.path(), "googlechat", &agents).is_err());
    std::fs::write(dir.join("agent.toml"), format!("{config}connection = true\n")).unwrap();
    assert!(targets(home.path(), "googlechat", &agents).is_err());
    crate::agent_channels::identity::clear(&label);
}

#[test]
fn status_projection_normalizes_existing_display_names() {
    let home = tempfile::tempdir().unwrap();
    let db = UserDb::new(&home.path().join("users.db")).unwrap();
    let user = db.create_user("admin@example.test", "Admin", "password-test", UserRole::Admin).unwrap();
    let started = chat_link::start(&db, &user.id, "telegram", "session").unwrap();
    let state = chat_link::status(&db, &user.id, &started.handshake_id).unwrap().unwrap();
    assert!(status_value(state)["display_name"].is_null());
    let name = format!("王\n\r\t\u{1b}\u{202E}\u{200B}{}", "明".repeat(250));
    let mut state = chat_link::status(&db, &user.id, &started.handshake_id).unwrap().unwrap();
    state.matched_display = Some(name);
    assert_eq!(status_value(state)["display_name"], json!(format!("王{}", "明".repeat(199))));
}

#[tokio::test]
async fn employee_can_link_own_chat() {
    let (home, db, handler, admin) = fixture().await;
    let member = db.create_user("member@example.test", "Member", "test-password", UserRole::Employee).unwrap();
    let ctx = db.live_user_context(&member.id).unwrap().unwrap();
    let list = payload(call(&handler, &ctx, SESSION_A, "me.chat_link.list", json!({})).await);
    assert_eq!(list["can_link"], false);
    assert_eq!(list["member_self_linking"]["enabled"], false);
    assert!(!ok(&call(&handler, &ctx, SESSION_A, "me.chat_link.start", json!({"channel":"telegram"})).await));
    let setting = json!({"enabled":true,"expected_revision":0,"acknowledge_risk":true});
    assert!(!ok(&call(&handler, &ctx, SESSION_A, "me.chat_link.settings.set", setting.clone()).await));
    assert!(!ok(&call(&handler, &admin, SESSION_A, "me.chat_link.settings.set",
        json!({"enabled":true,"expected_revision":0})).await));
    assert!(ok(&call(&handler, &admin, SESSION_A, "me.chat_link.settings.set", setting).await));
    crate::google_personal::DASHBOARD_SESSION.scope(Some((ctx.user_id.clone(), SESSION_A.into())), async {
        assert!(ok(&handler.handle("me.chat_link.list", json!({}), &ctx).await));
    }).await;
    let started = begin(&handler, &ctx).await;
    receive(&db, &started);
    let params = json!({"handshake_id":started["handshake_id"]});
    assert!(!ok(&call(&handler, &admin, SESSION_A, "me.chat_link.confirm", params.clone()).await));
    assert!(!ok(&call(&handler, &ctx, SESSION_B, "me.chat_link.confirm", params.clone()).await));
    assert!(ok(&call(&handler, &ctx, SESSION_A, "me.chat_link.confirm", params).await));
    assert!(db.approval_proof(&ctx.user_id, "telegram").unwrap().is_some());
    assert_eq!(db.query_audit_log(Some(&admin.user_id), Some("chat_link.member_policy_changed"), 10).unwrap().len(), 1);
    let audit = std::fs::read_to_string(home.path().join("security_audit.jsonl")).unwrap();
    assert!(audit.contains("chat_link_member_policy_changed"));
    assert!(!audit.contains(started["code"].as_str().unwrap()));
    let disabled = payload(call(&handler, &admin, SESSION_A, "me.chat_link.settings.set",
        json!({"enabled":false,"expected_revision":1})).await);
    assert_eq!(disabled["enabled"], false);
    assert_eq!(disabled["revision"], 2);
    assert_eq!(disabled["revoked_members"], 1);
    assert!(disabled.get("revoked_user_ids").is_none());
    assert!(db.channel_identities_for_user(&ctx.user_id).unwrap().is_empty());
    assert!(db.request_otp(&member.email).unwrap().is_none());
    assert_login_refused(call(&handler, &ctx, SESSION_A, "me.chat_link.list", json!({})).await);
    assert_login_refused(call(&handler, &ctx, SESSION_A, "me.chat_link.remove",
        json!({"channel":"telegram","channel_user_id":PRINCIPAL})).await);
    let fresh = db.live_user_context(&member.id).unwrap().unwrap();
    assert!(ok(&call(&handler, &fresh, SESSION_B, "me.chat_link.list", json!({})).await));
}

#[tokio::test]
async fn employee_link_grants_no_rm143_authority() {
    use crate::approval::{ApprovalStatus, decision_service::{self, Decider, DecisionRefusal, tests::Fixture}};
    for role in [UserRole::Employee, UserRole::Manager] {
        let mut f = Fixture::new();
        let db = f.db();
        let epoch = db.live_user_context(&f.ack).unwrap().unwrap().credential_epoch;
        chat_link::set_member_policy(db, &f.ack, epoch, 0, true, true).unwrap();
        let principal = "123456789";
        db.unbind_channel_identity("telegram", principal).unwrap();
        let member = db.create_user("member@example.test", "Ada", "test-password", role).unwrap();
        let started = chat_link::start(db, &member.id, "telegram", SESSION_A).unwrap();
        assert_eq!(chat_link::match_code(db, "telegram", &chat_link::parse_code(&started.code).unwrap(),
            principal, "telegram", principal, "Ada", true).unwrap(), chat_link::MatchOutcome::Matched);
        chat_link::confirm(db, &member.id, &started.handshake_id, SESSION_A).unwrap();
        assert!(db.approval_proof(&member.id, "telegram").unwrap().is_some());
        f.user = member.id;
        let id = f.simple(crate::expert_skills::SKILLS_ACTION_KIND).await;
        let proof = f.proof(&id).await;
        let rec = f.env.broker.get(&id).await.unwrap().unwrap();
        assert!(matches!(decision_service::validate_chat_identity(&f.env, &rec, true, &proof).await,
            Err(DecisionRefusal::Forbidden(_))));
        assert!(matches!(decision_service::decide(&f.env, &id, true, "", &Decider::ChatAdmin(proof)).await,
            Err(DecisionRefusal::Forbidden(_))));
        assert_eq!(f.status(&id).await, ApprovalStatus::Pending);
    }
}

#[tokio::test]
async fn chat_link_policy_security_audit_failure_prevents_enable() {
    let (home, db, handler, admin) = fixture().await;
    let audit_path = home.path().join("security_audit.jsonl");
    if audit_path.is_dir() {
        std::fs::remove_dir(&audit_path).unwrap();
    } else if audit_path.exists() {
        std::fs::remove_file(&audit_path).unwrap();
    }
    std::fs::create_dir(&audit_path).unwrap();
    assert!(!ok(&call(&handler, &admin, SESSION_A, "me.chat_link.settings.set",
        json!({"enabled":true,"expected_revision":0,"acknowledge_risk":true})).await));
    assert!(!chat_link::member_policy(&db).unwrap().enabled);
}

#[tokio::test]
async fn member_confirm_rechecks_config_and_policy() {
    let (home, db, handler, admin) = fixture().await;
    let member = db.create_user("member@example.test", "Member", "test-password", UserRole::Employee).unwrap();
    let ctx = db.live_user_context(&member.id).unwrap().unwrap();
    chat_link::set_member_policy(&db, &admin.user_id, admin.credential_epoch, 0, true, true).unwrap();
    let started = begin(&handler, &ctx).await;
    receive(&db, &started);
    let params = json!({"handshake_id":started["handshake_id"]});
    std::fs::write(home.path().join("config.toml"), "[malformed").unwrap();
    assert!(!ok(&call(&handler, &ctx, SESSION_A, "me.chat_link.confirm", params.clone()).await));
    std::fs::write(home.path().join("config.toml"), "[channels]\ntelegram_bot_token='fixture-token'\n").unwrap();
    chat_link::set_member_policy(&db, &admin.user_id, admin.credential_epoch, 1, false, false).unwrap();
    assert!(!ok(&call(&handler, &ctx, SESSION_A, "me.chat_link.confirm", params).await));
    assert!(db.approval_proofs(&member.id).unwrap().is_empty());
}


#[tokio::test]
async fn chat_link_policy_disable_retires_receipts_and_survives_cleanup_failure() {
    use crate::approval::{chat_admin::receipts, owner_confirm::press::tests::PressFixture};
    for fail_cleanup in [false, true] {
        let f = PressFixture::new("telegram").await;
        let home = f.f.home.path();
        let db = Arc::new(UserDb::new(&home.join("users.db")).unwrap());
        let actor = db.create_user("admin@example.test", "Admin", "test-password", UserRole::Admin).unwrap();
        let admin = db.live_user_context(&actor.id).unwrap().unwrap();
        chat_link::set_member_policy(&db, &actor.id, actor.credential_epoch, 0, true, true).unwrap();
        let handler = MethodHandler::new(home.to_path_buf()).await;
        handler.set_user_db(db.clone(), Arc::new(JwtConfig::new(b"test-secret-at-least-32-bytes-long!!"))).await;
        if fail_cleanup {
            f.f.broker.connection_for_tests().lock().await.execute_batch("CREATE TRIGGER fail_retirement BEFORE UPDATE ON chat_admin_cards
                WHEN NEW.status='retired' BEGIN SELECT RAISE(ABORT, 'fixture failure'); END;").unwrap();
        }
        let disabled = payload(call(&handler, &admin, SESSION_A, "me.chat_link.settings.set",
            json!({"enabled":false,"expected_revision":1})).await);
        assert_eq!(disabled["revoked_members"], 1);
        assert!(!chat_link::member_policy(&db).unwrap().enabled);
        let identities = db.channel_identities_for_user(&f.f.uid).unwrap();
        assert_eq!(identities.len(), 1);
        assert_eq!(identities[0].channel, "line");
        assert_eq!(identities[0].channel_user_id, "human");
        assert!(!identities.iter().any(|identity| {
            identity.channel == "telegram" && identity.channel_user_id == "123"
        }));
        if fail_cleanup {
            f.f.broker.connection_for_tests().lock().await.execute_batch("DROP TRIGGER fail_retirement").unwrap();
        }
        let receipt = receipts::owner_in_connection(&*f.f.broker.connection_for_tests().lock().await, &f.receipt.card_id).unwrap();
        assert_eq!(receipt.status, if fail_cleanup { "live" } else { "retired" });
        // The same live card cannot authorize a decision when cleanup failed.
        assert!(f.press("ok").await.refused_reason.is_some());
        f.pending().await;
    }
}

#[tokio::test]
async fn chat_link_admin_demotion_retires_receipts_and_survives_cleanup_failure() {
    use crate::approval::{chat_admin::receipts, owner_confirm::press::tests::PressFixture};
    for fail_cleanup in [false, true] {
        let f = PressFixture::new("telegram").await;
        let home = f.f.home.path();
        let db = Arc::new(UserDb::new(&home.join("users.db")).unwrap());
        let actor = db.create_user("admin@example.test", "Admin", "test-password", UserRole::Admin).unwrap();
        let admin = db.live_user_context(&actor.id).unwrap().unwrap();
        db.update_user(&f.f.uid, None, Some(UserRole::Admin), None).unwrap();
        let handler = MethodHandler::new(home.to_path_buf()).await;
        handler.set_user_db(db.clone(), Arc::new(JwtConfig::new(b"test-secret-at-least-32-bytes-long!!"))).await;
        if fail_cleanup {
            f.f.broker.connection_for_tests().lock().await.execute_batch("CREATE TRIGGER fail_retirement BEFORE UPDATE ON chat_admin_cards
                WHEN NEW.status='retired' BEGIN SELECT RAISE(ABORT, 'fixture failure'); END;").unwrap();
        }
        let updated = payload(handler.handle_users_update(
            json!({"user_id":f.f.uid,"role":"employee"}), &admin).await);
        assert_eq!(updated["status"], "updated");
        assert!(!chat_link::member_policy(&db).unwrap().enabled);
        let identities = db.channel_identities_for_user(&f.f.uid).unwrap();
        assert_eq!(identities.len(), 1);
        assert_eq!(identities[0].channel, "line");
        assert_eq!(identities[0].channel_user_id, "human");
        assert!(!identities.iter().any(|identity| {
            identity.channel == "telegram" && identity.channel_user_id == "123"
        }));
        if fail_cleanup {
            f.f.broker.connection_for_tests().lock().await.execute_batch("DROP TRIGGER fail_retirement").unwrap();
        }
        let receipt = receipts::owner_in_connection(&*f.f.broker.connection_for_tests().lock().await, &f.receipt.card_id).unwrap();
        assert_eq!(receipt.status, if fail_cleanup { "live" } else { "retired" });
        // The same live card cannot authorize a decision when cleanup failed.
        assert!(f.press("ok").await.refused_reason.is_some());
        f.pending().await;
    }
}
