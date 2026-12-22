//! Feishu commands treat every chat as shared unless Feishu marks it an
//! explicit 1:1 (`p2p`) chat (security review H4).

use super::*;
use crate::channel_reply::access_gate_tests::reply_ctx;
use crate::test_channel_provider::TestChannelProvider;

const APP: &str = "cli_feishu_commands";
const EMPLOYEE: &str = "ou_employee";
const ADMIN: &str = "ou_admin";
const AGENT: &str = "worker";
const DM: &str = "oc_personal";
const TOPIC: &str = "oc_team";

fn bind(db: &duduclaw_auth::UserDb, open_id: &str, role: duduclaw_auth::UserRole) -> String {
    let user = db
        .create_user(&format!("{open_id}@test.local"), open_id, "StaffPass-12345", role)
        .unwrap();
    db.bind_channel_identity(&user.id, "feishu", open_id, true).unwrap();
    db.bind_agent(&user.id, AGENT, duduclaw_auth::AccessLevel::Operator).unwrap();
    user.id
}

fn message(chat_type: Option<&str>) -> serde_json::Value {
    match chat_type {
        Some(kind) => serde_json::json!({ "chat_id": "oc_1", "chat_type": kind }),
        None => serde_json::json!({ "chat_id": "oc_1" }),
    }
}

#[test]
fn only_an_explicit_p2p_chat_is_one_to_one() {
    for kind in [Some("group"), Some("topic_group"), None, Some("future_kind"), Some("P2P"), Some("")] {
        let msg = message(kind);
        assert!(feishu_command_origin(&msg, "feishu:oc_1", "ou_a", "/new").shared, "{kind:?}");
    }
    let msg = message(Some("p2p"));
    assert!(!feishu_command_origin(&msg, "feishu:oc_1", "ou_a", "/new").shared);
}

async fn seed(ctx: &ReplyContext, chat: &str, sender: &str) -> crate::session::Session {
    let native = format!("feishu:{chat}");
    let route = crate::channel_reply::entry_gate_test_helpers::require_fixture_route(
        ctx, "feishu", APP, &native, sender, AGENT,
    ).await;
    let row = route.open_turn_session(ctx, &native).await.unwrap();
    assert_ne!(row.id, native);
    ctx.session_manager.append_message(&row.id, "user", sender, 1).await.unwrap();
    row
}

async fn assert_unchanged(ctx: &ReplyContext, row: &crate::session::Session, text: &str) {
    assert_eq!(
        ctx.session_manager.turn_generation(&row.id).await.unwrap().as_deref(),
        Some(row.created_at.as_str()),
    );
    let history = ctx.session_manager.get_messages(&row.id).await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].content, text);
}

fn assert_reply(request: &crate::test_channel_provider::CapturedRequest, chat: &str, expected: &str) {
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/open-apis/im/v1/messages");
    assert_eq!(request.body["receive_id"], chat);
    assert_eq!(request.body["msg_type"], "text");
    let content: serde_json::Value = serde_json::from_str(request.body["content"].as_str().unwrap()).unwrap();
    assert!(content["text"].as_str().unwrap().starts_with(expected), "{content}");
}

#[tokio::test]
async fn non_admin_cannot_clear_a_topic_group_missing_or_unknown_chat() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.toml"), format!(
        "[channels]\nfeishu_app_id='{APP}'\nfeishu_app_secret='synthetic-feishu-command-secret'\nfeishu_verification_token='feishu-fixture-token'\n"
    )).unwrap();
    crate::trigger_route::tests::write_agent(
        &home.path().join("agents"), AGENT, "Feishu commands", "", "specialist", "",
    );
    let ctx = Arc::new(reply_ctx(home.path()));
    ctx.registry.write().await.scan().await.unwrap();
    let db = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
    let employee = bind(&db, EMPLOYEE, duduclaw_auth::UserRole::Employee);
    let admin = bind(&db, ADMIN, duduclaw_auth::UserRole::Admin);
    let (plan, digest) = crate::channel_routes::fixture_plan(home.path(), "feishu-command-routes", &[
        ("feishu", APP, "feishu:oc_personal", EMPLOYEE, &employee, AGENT),
        ("feishu", APP, "feishu:oc_team", EMPLOYEE, &employee, AGENT),
        ("feishu", APP, "feishu:oc_team", ADMIN, &admin, AGENT),
    ]);
    crate::channel_routes::apply(home.path(), &plan, &digest).unwrap();

    let dm = seed(&ctx, DM, EMPLOYEE).await;
    let group_employee = seed(&ctx, TOPIC, EMPLOYEE).await;
    let group_admin = seed(&ctx, TOPIC, ADMIN).await;
    let provider = TestChannelProvider::start().await;
    let http = reqwest::Client::builder().no_proxy()
        .resolve("open.feishu.cn", "127.0.0.1:9".parse().unwrap())
        .timeout(std::time::Duration::from_secs(1))
        .build().unwrap();
    let state = Arc::new(FeishuState::new(ctx.clone(), http));
    let credentials = state.credentials().await.unwrap();
    state.cache_refreshed_token(&credentials, Secret::new(provider.token.clone()).unwrap())
        .await.unwrap();
    let submit = async |event: &str, chat: &str, sender: &str, kind: Option<&str>, command: &str| {
        let mut message = serde_json::json!({
            "chat_id": chat, "message_type": "text", "message_id": format!("om_{event}"),
            "content": serde_json::json!({"text": command}).to_string(),
        });
        if let Some(kind) = kind {
            message["chat_type"] = kind.into();
        }
        let envelope = serde_json::json!({
            "header": {"event_type":"im.message.receive_v1", "event_id":event, "app_id":APP,
                       "token":"feishu-fixture-token"},
            "event": {"sender":{"sender_type":"user", "sender_id":{"open_id":sender}}, "message":message},
        });
        let response = accept_webhook(
            State(state.clone()), HeaderMap::new(), Bytes::from(serde_json::to_vec(&envelope).unwrap()),
        ).await;
        assert_eq!(response.status(), StatusCode::OK);
    };
    for (i, kind) in [Some("topic_group"), None, Some("future_kind"), Some("group")].into_iter().enumerate() {
        for (j, command) in ["/new", "/compact"].into_iter().enumerate() {
            provider.enqueue_response("/im/v1/messages", serde_json::json!({"code":0}));
            submit(&format!("group-{i}-{j}"), TOPIC, EMPLOYEE, kind, command).await;
            let requests = provider.requests();
            assert_eq!(requests.len(), i * 2 + j + 1);
            assert_reply(requests.last().unwrap(), TOPIC, crate::chat_commands::GROUP_RESET_REFUSED);
        }
    }
    assert_unchanged(&ctx, &group_employee, EMPLOYEE).await;
    assert_unchanged(&ctx, &group_admin, ADMIN).await;
    assert_unchanged(&ctx, &dm, EMPLOYEE).await;

    // The same admitted sender cannot clear a chat outside that admission.
    let before = provider.requests().len();
    submit("missing-route", "oc_other", EMPLOYEE, Some("p2p"), "/new").await;
    assert_eq!(provider.requests().len(), before);
    assert_unchanged(&ctx, &dm, EMPLOYEE).await;

    provider.enqueue_response("/im/v1/messages", serde_json::json!({"code":0}));
    submit("own-dm", DM, EMPLOYEE, Some("p2p"), "/new").await;
    let requests = provider.requests();
    assert_eq!(requests.len(), before + 1);
    assert_eq!(requests.last().unwrap().authorization.as_deref(), Some(format!("Bearer {}", provider.token).as_str()));
    assert_reply(requests.last().unwrap(), DM, "✅");
    submit("own-dm", DM, EMPLOYEE, Some("p2p"), "/new").await;
    assert_eq!(provider.requests().len(), before + 1);
    assert!(ctx.session_manager.turn_generation(&dm.id).await.unwrap().is_none());
    assert_unchanged(&ctx, &group_employee, EMPLOYEE).await;
    assert_unchanged(&ctx, &group_admin, ADMIN).await;

    provider.enqueue_response("/im/v1/messages", serde_json::json!({"code":0}));
    submit("admin-topic", TOPIC, ADMIN, Some("topic_group"), "/new").await;
    let requests = provider.requests();
    assert_eq!(requests.len(), before + 2);
    assert_reply(requests.last().unwrap(), TOPIC, "✅");
    assert!(ctx.session_manager.turn_generation(&group_admin.id).await.unwrap().is_none());
    assert_unchanged(&ctx, &group_employee, EMPLOYEE).await;

    let reopened = seed(&ctx, DM, EMPLOYEE).await;
    db.unbind_channel_identity("feishu", EMPLOYEE).unwrap();
    submit("revoked-dm", DM, EMPLOYEE, Some("p2p"), "/new").await;
    assert_eq!(provider.requests().len(), before + 2);
    assert_unchanged(&ctx, &reopened, EMPLOYEE).await;
    assert_unchanged(&ctx, &group_employee, EMPLOYEE).await;
    let conn = ctx.session_manager.acquire().await;
    let archived: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sessions WHERE archive_reason='user' AND archived_at IS NOT NULL",
        [], |row| row.get(0),
    ).unwrap();
    assert_eq!(archived, 2);
    drop(conn);
    for raw in ["feishu:oc_personal", "feishu:oc_team", "feishu:oc_other"] {
        assert!(ctx.session_manager.turn_generation(raw).await.unwrap().is_none(), "{raw}");
    }
}


#[tokio::test]
async fn tenant_token_rejects_same_app_secret_rotation_and_stale_refresh() {
    let home = tempfile::tempdir().unwrap();
    let configure = |secret| {
        std::fs::write(home.path().join("config.toml"), format!(
            "[channels]\nfeishu_app_id='{APP}'\nfeishu_app_secret='{secret}'\n"
        )).unwrap();
    };
    configure("synthetic-first");
    let state = FeishuState::new(Arc::new(reply_ctx(home.path())), reqwest::Client::new());
    let original = state.credentials().await.unwrap();
    let old_token = state.cache_refreshed_token(&original, Secret::new("old-token").unwrap())
        .await.unwrap();
    assert!(state.current_token(&old_token, APP).await);
    assert!(state.cached_token(&original).await.is_some());

    configure("synthetic-new");
    let changed = state.credentials().await.unwrap();
    assert!(state.cached_token(&changed).await.is_none());
    assert!(!state.current_token(&old_token, APP).await);
    assert!(state.cache_refreshed_token(&original, Secret::new("late-token").unwrap())
        .await.is_none());
    let new_token = state.cache_refreshed_token(&changed, Secret::new("new-token").unwrap())
        .await.unwrap();
    assert!(state.current_token(&new_token, APP).await);
    configure("");
    assert!(!state.current_token(&new_token, APP).await);
}


#[tokio::test]
async fn document_message_rechecks_credentials_after_file_upload() {
    use crate::channel_sender::ChannelSender;
    use serde_json::json;

    let home = tempfile::tempdir().unwrap();
    let configure = |secret: &str| {
        std::fs::write(home.path().join("config.toml"), format!(
            "[channels]\nfeishu_app_id='{APP}'\nfeishu_app_secret='{secret}'\n"
        )).unwrap();
    };
    configure("synthetic-file-secret");
    let state = Arc::new(FeishuState::new(Arc::new(reply_ctx(home.path())), reqwest::Client::new()));
    let provider = TestChannelProvider::start().await;
    let credentials = state.credentials().await.unwrap();
    let token = state.cache_refreshed_token(
        &credentials, Secret::new(provider.token.clone()).unwrap(),
    ).await.unwrap();
    let http = reqwest::Client::builder().no_proxy()
        .resolve("open.feishu.cn", "127.0.0.1:9".parse().unwrap())
        .timeout(std::time::Duration::from_secs(2))
        .build().unwrap();
    let sender = crate::channel_sender::FeishuSender {
        home_dir: home.path().to_path_buf(),
        access_token: provider.token.clone(),
        chat_id: TOPIC.to_string(),
        http,
    };
    let guard = || Arc::new(FeishuDocumentAccess {
        state: state.clone(),
        token: token.clone(),
        source: crate::channel_reply::ReplyDeliveryFence::test_live(),
    });
    let send = || crate::channel_routes::check_transport(
        guard(), sender.send_document(b"synthetic document", "test.txt", "text/plain"),
    );
    let path = "/open-apis/im/v1/files";
    let message = "/open-apis/im/v1/messages";
    provider.enqueue_response(path, json!({"code": 0, "data": {"file_key": "file_stable"}}));
    provider.enqueue_response(message, json!({"code": 0, "data": {"message_id": "om_stable"}}));
    send().await.unwrap();
    let stable = provider.requests();
    assert_eq!(stable.len(), 2);
    assert_eq!(stable[0].path, path);
    assert_eq!(stable[1].path, message);
    assert_eq!(stable[1].body["receive_id"], TOPIC);
    assert_eq!(stable[1].body["msg_type"], "file");
    let body: serde_json::Value = serde_json::from_str(stable[1].body["content"].as_str().unwrap()).unwrap();
    assert_eq!(body["file_key"], "file_stable");

    provider.enqueue_response(path, json!({"code": 0, "data": {"file_key": "file_stale"}}));
    let (arrived, release) = provider.hold_response(path);
    let refresh = async {
        arrived.await.unwrap();
        configure("synthetic-rotated-file-secret");
        release.send(()).unwrap();
    };
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(send(), refresh)
    }).await.unwrap();
    assert!(result.unwrap_err().to_string().contains("channel reply authority changed"));
    let requests = provider.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[2].path, path);
}


#[tokio::test]
async fn document_send_reports_upload_and_message_provider_failures() {
    use crate::channel_sender::ChannelSender;
    use serde_json::json;

    let home = tempfile::tempdir().unwrap();
    let make_sender = |token: &str| crate::channel_sender::FeishuSender {
        home_dir: home.path().to_path_buf(),
        access_token: token.to_owned(),
        chat_id: TOPIC.to_string(),
        http: reqwest::Client::builder().no_proxy()
            .resolve("open.feishu.cn", "127.0.0.1:9".parse().unwrap())
            .timeout(std::time::Duration::from_secs(2))
            .build().unwrap(),
    };
    let upload = "/open-apis/im/v1/files";
    let message = "/open-apis/im/v1/messages";
    let file_receipt = || json!({"code": 0, "data": {"file_key": "file_fixture"}});
    let broken_http = TestChannelProvider::start().await;
    let sender = make_sender(&broken_http.token);
    broken_http.enqueue_response(upload, file_receipt());
    broken_http.refuse();
    let err = sender.send_document(b"file", "test.txt", "text/plain").await.unwrap_err();
    assert!(err.to_string().contains("503"));
    assert_eq!(broken_http.requests().len(), 1);
    assert_eq!(broken_http.requests()[0].path, upload);

    let provider = TestChannelProvider::start().await;
    let sender = make_sender(&provider.token);
    provider.enqueue_response(upload, json!({"code": 230001, "data": {"file_key": "file_ignored"}}));
    let err = sender.send_document(b"file", "test.txt", "text/plain").await.unwrap_err();
    assert!(err.to_string().contains("230001"));
    assert_eq!(provider.requests().len(), 1);
    assert_eq!(provider.requests()[0].path, upload);

    provider.enqueue_response(upload, file_receipt());
    provider.enqueue_response(message, json!({"code": 230055}));
    let err = sender.send_document(b"file", "test.txt", "text/plain").await.unwrap_err();
    assert!(err.to_string().contains("230055"));
    let attempts = provider.requests();
    assert_eq!(attempts.len(), 3);
    assert_eq!(attempts[1].path, upload);
    assert_eq!(attempts[2].path, message);
}
