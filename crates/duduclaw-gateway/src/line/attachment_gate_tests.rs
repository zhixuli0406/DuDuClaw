use super::*;
use crate::channel_reply::entry_gate_test_helpers::{
    misaligned_worker, assert_no_saved_attachments, assert_refused_before_any_side_effect,
};
use crate::test_channel_provider::TestChannelProvider;

#[tokio::test(flavor = "current_thread")]
async fn rm246_line_stored_employee_refuses_files_in_the_shared_worker_handler() {
    let provider = TestChannelProvider::start().await;
    let (home, ctx, _runtime, calls) = misaligned_worker("").await;
    let ctx = Arc::new(ctx);
    let before = crate::model_call_probe::calls();
    let state = LineState {
        home_dir: home.path().to_path_buf(), ctx: ctx.clone(), http: reqwest::Client::new(),
        channel_status: ctx.channel_status.clone(), event_tx: ctx.event_tx.clone(), ingress: None,
    };
    let event: LineEvent = serde_json::from_value(serde_json::json!({
        "type":"message", "webhookEventId":"E1", "replyToken":"R1",
        "source":{"type":"user", "userId":"42"},
        "message":{"type":"file", "id":"M1", "fileName":"report.pdf",
            "contentProvider":{"type":"external", "originalContentUrl":"https://example.invalid/report.pdf"}}
    })).unwrap();
    let db = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
    let user = db.create_user("line@example.test", "Synthetic", "Synthetic-234567", duduclaw_auth::UserRole::Employee).unwrap();
    db.bind_agent(&user.id, "worker", duduclaw_auth::AccessLevel::Operator).unwrap();
    db.bind_channel_identity(&user.id, "line", "42", true).unwrap();
    let (plan, digest) = crate::channel_routes::fixture_plan(home.path(), "line-media", &[
        ("line", "line-bot-A", "line:42", "42", &user.id, "worker"),
    ]);
    crate::channel_routes::apply(home.path(), &plan, &digest).unwrap();
    let route = crate::channel_routes::admit(&ctx, "line", "line-bot-A", "line:42", "42").await.unwrap();
    let original = serde_json::json!({"destination":"line-bot-A","route_revision":route.stamp()});
    assert!(ingress::stamped_route(&state, &event, &original).await.unwrap().is_some());
    assert!(ingress::stamped_route(&state, &event, &serde_json::json!({"destination":"line-bot-A"})).await.is_err());
    crate::channel_routes::scope(Some(route), process_line_events(vec![event], &state, &provider.token, "worker", "line-bot-A", None)).await;
    assert!(provider.requests().iter().any(|r| r.body["messages"][0]["text"].as_str()
        .is_some_and(|text| text.contains("model_provider_mismatch"))));
    assert_no_saved_attachments(home.path());
    assert_refused_before_any_side_effect(&ctx, "line:42", &calls, before).await;
}
