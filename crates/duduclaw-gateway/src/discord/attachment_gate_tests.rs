use super::*;
use crate::channel_reply::entry_gate_test_helpers::{
    misaligned_worker, assert_no_saved_attachments, assert_refused_before_any_side_effect,
};
use crate::test_channel_provider::TestChannelProvider;

fn message(text: &str) -> Value {
    json!({
        "id": "M1", "channel_id": "C1",
        "author": { "id": "42", "username": "Sender", "bot": false },
        "content": text,
        "attachments": [{ "url": "https://example.invalid/report.pdf",
            "filename": "report.pdf", "content_type": "application/pdf" }]
    })
}

fn bind_attachment_routes(home: &std::path::Path, routes: &[(&str, &str)]) {
    use duduclaw_auth::{AccessLevel, UserDb, UserRole};

    let db = UserDb::new(&home.join("users.db")).unwrap();
    let user = db.create_user(
        "attachment-member@example.test", "Attachment member", "Synthetic-Media-34567", UserRole::Employee,
    ).unwrap();
    db.bind_channel_identity(&user.id, "discord", "42", true).unwrap();
    for &(_, employee) in routes {
        db.bind_agent(&user.id, employee, AccessLevel::Operator).unwrap();
    }
    let bindings: Vec<_> = routes.iter().map(|&(session, employee)| {
        ("discord", "A1", session, "42", user.id.as_str(), employee)
    }).collect();
    let (plan, digest) = crate::channel_routes::fixture_plan(home, "discord-media-fixture", &bindings);
    crate::channel_routes::apply(home, &plan, &digest).unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn broken_bot_employee_decline_with_attachment_reaches_decision_fastlane() {
    use crate::channel_decision_route::test_support::{provider_sent_text, status_of};
    use crate::decision_notify::native_loop_fixture::{NativeCuFixture, pending_native_request};

    let provider = TestChannelProvider::start().await;
    let fixture = NativeCuFixture::new(&provider.token).await;
    let id = pending_native_request(&fixture, crate::approval::DecisionContext {
        channel: "discord".into(), account_id: "A1".into(),
        conversation_id: "C1".into(), principal_id: "42".into(),
    }).await;
    let path = fixture.home.path().join("agents/alice/agent.toml");
    let policy = crate::approval::policy_revision(fixture.home.path(), "alice").unwrap();
    let raw = std::fs::read_to_string(&path).unwrap();
    // Keep the approval's authority binding current while breaking model admission.
    std::fs::write(path, format!("{raw}\n[runtime]\nprovider='codex'\n[model]\npreferred='claude-opus-4-6'\n")).unwrap();
    assert_eq!(crate::approval::policy_revision(fixture.home.path(), "alice").unwrap(), policy);
    assert_eq!(crate::entry_gate::check_task_assignee(fixture.home.path(), "alice").unwrap_err().code(),
        "model_provider_mismatch");
    assert!(agent_selection::explicit_agent(&fixture.ctx, Some("alice"), "").await.is_err());
    let records = ordinary_dispatch_probe::install(&provider.token);

    handle_message_create(&message(&format!("<@BOT> deny {}", id.as_str())), "BOT",
        &reqwest::Client::new(), &provider.token, &fixture.ctx, Some("alice"), "A1").await;

    assert_eq!(status_of(fixture.home.path(), &id).await, crate::approval::ApprovalStatus::Denied);
    assert!(!provider_sent_text(&provider, crate::channel_reply::SELECTED_AGENT_UNAVAILABLE));
    assert_eq!(attachment_download_probe::count(&provider.token), 0);
    assert_no_saved_attachments(fixture.home.path());
    assert!(!fixture.home.path().join("agents/alice/attachments").exists());
    assert!(records.lock().unwrap().is_empty());
    ordinary_dispatch_probe::remove(&provider.token);
}

#[tokio::test(flavor = "current_thread")]
async fn unavailable_bot_command_with_files_returns_only_setup_guidance() {
    let provider = TestChannelProvider::start().await;
    let (home, ctx, _runtime, calls) = misaligned_worker("").await;
    let ctx = Arc::new(ctx);
    let before = crate::model_call_probe::calls();
    let channel = (uuid::Uuid::new_v4().as_u128() as u64).to_string();
    provider.enqueue_response(
        &format!("/channels/{channel}"),
        json!({"id":channel, "type":0, "guild_id":"G1"}),
    );
    let mut data = message("<@BOT> /new");
    data["channel_id"] = json!(channel);
    data["guild_id"] = json!("G1");
    data["mentions"] = json!([{ "id": "BOT" }]);

    handle_message_create(&data, "BOT", &reqwest::Client::new(),
        &provider.token, &ctx, Some("missing-worker"), "A1").await;

    assert!(provider.requests().iter().any(|r| r.body["content"].as_str()
        == Some(crate::channel_routes::SETUP_NOTICE)));
    assert!(!crate::channel_decision_route::test_support::provider_sent_text(
        &provider, crate::channel_reply::SELECTED_AGENT_UNAVAILABLE));
    assert_eq!(attachment_download_probe::count(&provider.token), 0);
    assert_no_saved_attachments(home.path());
    assert_refused_before_any_side_effect(&ctx, &format!("discord:{channel}"), &calls, before).await;
}

#[tokio::test(flavor = "current_thread")]
async fn refused_message_never_downloads_writes_or_enters_work() {
    for malformed in [false, true] {
        let provider = TestChannelProvider::start().await;
        let (home, ctx, _runtime, calls) = misaligned_worker("").await;
        let channel = (uuid::Uuid::new_v4().as_u128() as u64).to_string();
        let session = format!("discord:{channel}");
        bind_attachment_routes(home.path(), &[(session.as_str(), "worker")]);
        if malformed {
            std::fs::write(home.path().join("agents/worker/agent.toml"), "[model").unwrap();
        }
        let ctx = Arc::new(ctx);
        let before = crate::model_call_probe::calls();
        let mut data = message("檢查附件");
        data["channel_id"] = json!(channel);
        handle_message_create(&data, "BOT", &reqwest::Client::new(),
            &provider.token, &ctx, Some("worker"), "A1").await;
        let code = if malformed { crate::channel_routes::SETUP_NOTICE } else { "model_provider_mismatch" };
        assert!(provider.requests().iter().any(|r|
            r.body["content"].as_str().is_some_and(|text| text.contains(code))));
        assert_eq!(attachment_download_probe::count(&provider.token), 0);
        assert_no_saved_attachments(home.path());
        assert_refused_before_any_side_effect(&ctx, &session, &calls, before).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn rm246_safety_words_keep_verified_admin_control_before_runtime_validation() {
    use crate::channel_decision_route::test_support::provider_sent_text;
    use crate::channel_reply::entry_gate_test_helpers::require_fixture_route;
    use duduclaw_auth::{AccessLevel, UserDb, UserRole};
    use duduclaw_security::failsafe::FailsafeLevel::{L0Normal, L4Halted};

    let provider = TestChannelProvider::start().await;
    let other_app = TestChannelProvider::start().await;
    let (home, ctx, _runtime, calls) = misaligned_worker("").await;
    let ctx = Arc::new(ctx);
    let before = crate::model_call_probe::calls();
    let channel = (uuid::Uuid::new_v4().as_u128() as u64).to_string();
    let session = format!("discord:{channel}");
    let users = UserDb::new(&home.path().join("users.db")).unwrap();
    let mut bindings = Vec::new();
    for (sender, email, role) in [
        ("42", "safety-admin@example.test", UserRole::Admin),
        ("43", "safety-member@example.test", UserRole::Employee),
    ] {
        let user = users
            .create_user(email, sender, "Synthetic-123456", role)
            .unwrap();
        users
            .bind_channel_identity(&user.id, "discord", sender, true)
            .unwrap();
        users
            .bind_agent(&user.id, "worker", AccessLevel::Operator)
            .unwrap();
        bindings.push((sender, user.id));
    }
    let routes: Vec<_> = bindings
        .iter()
        .map(|(sender, user)| {
            (
                "discord",
                "A1",
                session.as_str(),
                *sender,
                user.as_str(),
                "worker",
            )
        })
        .collect();
    let operation = "discord-safety-profile";
    let (plan, digest) = crate::channel_routes::fixture_plan(home.path(), operation, &routes);
    let receipt = crate::channel_routes::apply(home.path(), &plan, &digest).unwrap();
    ctx.channel_settings
        .set("discord", "global", keys::ADMIN_USERS, r#"["42"]"#)
        .await
        .unwrap();
    let admin = require_fixture_route(&ctx, "discord", "A1", &session, "42", "worker").await;
    let member = require_fixture_route(&ctx, "discord", "A1", &session, "43", "worker").await;
    assert!(
        crate::channel_routes::admit(&ctx, "discord", "A2", &session, "42")
            .await
            .is_none()
    );
    assert_eq!(
        crate::entry_gate::check_task_assignee(home.path(), "worker")
            .unwrap_err()
            .code(),
        "model_provider_mismatch"
    );

    let run = async |app: &str, sender: &str, content: &str| {
        let target = if app == "A1" { &provider } else { &other_app };
        let reply_path = format!("/channels/{channel}/messages");
        let bot_authorization = format!("Bot {}", target.token);
        let mut data = message(content);
        data["id"] = json!(uuid::Uuid::new_v4().to_string());
        data["channel_id"] = json!(channel);
        data["author"]["id"] = json!(sender);
        data["attachments"][0]["url"] = json!("http://127.0.0.1:1/report.pdf");
        let start = target.requests().len();
        handle_message_create(
            &data,
            "BOT",
            &reqwest::Client::new(),
            &target.token,
            &ctx,
            Some("worker"),
            app,
        )
        .await;
        let requests = target.requests();
        requests[start..]
            .iter()
            .map(|request| {
                assert_eq!(request.method, "POST");
                assert!(request.path.ends_with(reply_path.as_str()));
                assert_eq!(
                    request.authorization.as_deref(),
                    Some(bot_authorization.as_str())
                );
                request.body["content"]
                    .as_str()
                    .expect("command text only")
                    .to_owned()
            })
            .collect::<Vec<_>>()
    };
    let failsafe = ctx.failsafe.as_ref().unwrap();
    let snapshot = async || {
        failsafe
            .active_states()
            .await
            .into_iter()
            .map(|(scope, state)| {
                (
                    scope,
                    (
                        state.level,
                        state.since,
                        state.reason,
                        state.auto_recover_at,
                    ),
                )
            })
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let other_scope = "discord:already-halted";
    let idle_scope = "discord:no-local-halt";
    assert!(snapshot().await.is_empty());

    run("A1", "42", "!STOP").await;
    assert_eq!(failsafe.get_level(&session).await, L4Halted);
    assert!(provider_sent_text(&provider, "Agent stopped"));
    run("A1", "42", "!STATUS").await;
    assert!(provider_sent_text(&provider, "Level: L4"));

    let local_halt = snapshot().await;
    for command in ["!RESUME", "!STOP ALL", "!STOP"] {
        let replies = run("A1", "43", command).await;
        assert_eq!(replies.len(), 1);
        assert!(replies[0].contains("此指令僅限管理員使用"), "{replies:?}");
        assert_eq!(snapshot().await, local_halt, "non-admin: {command}");

        let replies = run("A2", "42", command).await;
        if command == "!RESUME" {
            // A fresh DM gets the existing setup guidance. Subsequent
            // requests share the refusal throttle for this conversation.
            assert_eq!(replies, [crate::channel_routes::SETUP_NOTICE]);
        } else {
            assert!(
                replies
                    .iter()
                    .all(|text| text == crate::channel_routes::SETUP_NOTICE)
            );
        }
        assert_eq!(snapshot().await, local_halt, "wrong app: {command}");
    }

    run("A1", "42", "!RESUME").await;
    assert!(failsafe.get_state(&session).await.is_none());
    assert!(provider_sent_text(&provider, "Agent resumed"));

    // The adapter command interceptor can set the global marker and halt
    // previously active scopes. The inline handler is tested separately.
    failsafe
        .force_halt(&session, "pre-existing current halt")
        .await;
    failsafe
        .force_halt(other_scope, "pre-existing local halt")
        .await;
    assert!(admin.current(&ctx).await);
    assert!(admin.matches("discord", "A1", &session, "42"));
    assert!(crate::channel_reply::is_channel_admin(&ctx, "discord", &["42"]).await);
    let replies = run("A1", "42", "!STOP ALL").await;
    assert_eq!(replies.len(), 1);
    assert!(replies[0].contains("all agents halted"), "{replies:?}");
    let global_halt = snapshot().await;
    assert_eq!(global_halt.len(), 3);
    for scope in ["__global__", &session, other_scope] {
        assert_eq!(global_halt[scope].0, L4Halted, "{scope}");
        assert_eq!(global_halt[scope].2, "safety word: !STOP ALL", "{scope}");
    }
    assert!(
        !global_halt.contains_key(idle_scope),
        "global stop does not create local entries for idle scopes"
    );

    let replies = run("A1", "43", "!RESUME").await;
    assert_eq!(replies.len(), 1);
    assert!(replies[0].contains("此指令僅限管理員使用"), "{replies:?}");
    assert_eq!(snapshot().await, global_halt);
    let replies = run("A2", "42", "!RESUME").await;
    assert!(
        replies
            .iter()
            .all(|text| text == crate::channel_routes::SETUP_NOTICE)
    );
    assert_eq!(snapshot().await, global_halt);

    let replies = run("A1", "42", "!RESUME").await;
    assert_eq!(replies.len(), 1);
    assert!(
        replies[0].contains("Global halt also cleared"),
        "{replies:?}"
    );
    let resumed = snapshot().await;
    assert!(!resumed.contains_key("__global__"));
    assert!(!resumed.contains_key(&session));
    assert_eq!(resumed.len(), 1);
    assert_eq!(
        resumed[other_scope], global_halt[other_scope],
        "direct resume preserves the other scope"
    );

    let profile = home.path().join("agents/worker/agent.toml");
    let readable = std::fs::read_to_string(&profile).unwrap();
    std::fs::write(&profile, "[runtime").unwrap();
    assert!(!admin.current(&ctx).await);
    assert!(!member.current(&ctx).await);
    for command in ["!STOP", "!STOP ALL", "!RESUME", "!STATUS", "讀取附件"] {
        let replies = run("A1", "42", command).await;
        assert!(
            replies
                .iter()
                .all(|text| text == crate::channel_routes::SETUP_NOTICE),
            "{command}: {replies:?}"
        );
        assert_eq!(failsafe.get_level(&session).await, L0Normal);
        assert_eq!(snapshot().await, resumed, "unreadable profile: {command}");
    }
    assert_eq!(std::fs::read_to_string(&profile).unwrap(), "[runtime");

    std::fs::write(&profile, readable).unwrap();
    assert!(
        admin.current(&ctx).await,
        "profile repair alone restores this grant"
    );
    let revision = receipt["applied_revision"].as_u64().unwrap();
    crate::channel_routes::rollback(home.path(), operation, revision).unwrap();
    assert!(!admin.current(&ctx).await);
    assert!(!member.current(&ctx).await);
    assert!(crate::channel_reply::is_channel_admin(&ctx, "discord", &["42"]).await);
    for scope in ["__global__", &session] {
        failsafe
            .force_halt(scope, "fixture halt after revocation")
            .await;
    }
    let revoked = snapshot().await;
    for command in ["!STOP", "!STOP ALL", "!RESUME"] {
        let replies = run("A1", "42", command).await;
        assert!(
            replies
                .iter()
                .all(|text| text == crate::channel_routes::SETUP_NOTICE)
        );
        assert_eq!(snapshot().await, revoked, "revoked route: {command}");
    }
    for scope in ["__global__", &session] {
        failsafe.resume(scope).await;
    }
    for token in [&provider.token, &other_app.token] {
        assert_eq!(attachment_download_probe::count(token), 0);
    }
    assert_no_saved_attachments(home.path());
    assert_refused_before_any_side_effect(&ctx, &session, &calls, before).await;
}

#[tokio::test(flavor = "current_thread")]
async fn broken_employee_drops_files_but_help_still_runs() {
    let provider = TestChannelProvider::start().await;
    let (home, ctx, _runtime, calls) = misaligned_worker("").await;
    let ctx = Arc::new(ctx);
    let before = crate::model_call_probe::calls();
    handle_message_create(&message("<@BOT> /help"), "BOT", &reqwest::Client::new(),
        &provider.token, &ctx, Some("worker"), "A1").await;
    assert!(provider.requests().iter().any(|r|
        r.body["content"].as_str().is_some_and(|text| !text.is_empty()
            && !text.contains("model_provider_mismatch"))));
    assert_eq!(attachment_download_probe::count(&provider.token), 0);
    assert_no_saved_attachments(home.path());
    assert_refused_before_any_side_effect(&ctx, "discord:C1", &calls, before).await;
}

#[tokio::test(flavor = "current_thread")]
async fn new_thread_for_differently_bound_employee_stops_before_media_or_thread_creation() {
    let provider = TestChannelProvider::start().await;
    let (home, ctx, _runtime, calls) = misaligned_worker("").await;
    let channel = (uuid::Uuid::new_v4().as_u128() as u64).to_string();
    let parent = format!("discord:{channel}");
    let child = "discord:thread:7001";
    bind_attachment_routes(home.path(), &[(parent.as_str(), "main"), (child, "worker")]);
    ctx.channel_settings.set("discord", "G1", keys::AUTO_THREAD, "true").await.unwrap();
    let ctx = Arc::new(ctx);
    let before = crate::model_call_probe::calls();
    provider.enqueue_response(
        &format!("/channels/{channel}"),
        json!({"id":channel, "type":0, "guild_id":"G1"}),
    );
    let mut data = message("<@BOT> 檢查附件");
    data["id"] = json!("7001");
    data["channel_id"] = json!(channel);
    data["guild_id"] = json!("G1");
    data["mentions"] = json!([{"id":"BOT"}]);
    handle_message_create(&data, "BOT", &reqwest::Client::new(),
        &provider.token, &ctx, None, "A1").await;
    let requests = provider.requests();
    assert!(!requests.iter().any(|r| r.path.ends_with("/threads")));
    assert!(!requests.iter().any(|r| r.path.ends_with("/channels/7001/messages")));
    assert!(requests.iter().any(|r| r.body["content"].as_str().is_some_and(|text| {
        text.contains("這則訊息的對話串尚未開通")
    })));
    assert_eq!(attachment_download_probe::count(&provider.token), 0);
    assert_no_saved_attachments(home.path());
    assert_refused_before_any_side_effect(&ctx, &parent, &calls, before).await;
    assert_refused_before_any_side_effect(&ctx, child, &calls, before).await;
}
