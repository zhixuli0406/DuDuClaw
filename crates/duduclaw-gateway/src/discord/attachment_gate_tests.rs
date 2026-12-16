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
