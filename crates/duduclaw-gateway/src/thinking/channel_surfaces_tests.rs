//! L5: the presenter against a local fixture standing in for each platform
//! API (no real Telegram / Discord / Slack call).

use super::*;
use crate::test_channel_provider::TestChannelProvider;
use crate::thinking::channel_presenter::ChannelThinking;
use crate::thinking::{ThinkingEvent, ThinkingKind, ThinkingPhase};
use crate::trigger_route::texts::Lang;
use duduclaw_core::show_thinking::ShowThinking;
use std::sync::Arc;

const SECRET_FREE_SUMMARY: &str = "先比對兩份報表〔已遮蔽·EMAIL〕";

fn summary_events() -> Vec<ThinkingEvent> {
    let mut start = ThinkingEvent::new("t0", ThinkingPhase::Start, ThinkingKind::Summary, "claude_cli");
    start.started_at = Some(crate::thinking::now_ms());
    let end = ThinkingEvent {
        text: Some(SECRET_FREE_SUMMARY.into()),
        line: Some(SECRET_FREE_SUMMARY.into()),
        ..ThinkingEvent::new("t0", ThinkingPhase::End, ThinkingKind::Summary, "claude_cli")
    };
    vec![start, end]
}

async fn run(p: &Arc<ChannelThinking>, show: ShowThinking) {
    p.set_show(show);
    for ev in summary_events() {
        p.observe(&ev);
    }
    // Let the status task post its first message.
    for _ in 0..50 {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        if p.is_status_posted().await {
            break;
        }
    }
    assert!(p.finish().await.is_none());
}

#[tokio::test]
async fn telegram_posts_one_status_and_edits_it_into_an_expandable_summary() {
    let provider = TestChannelProvider::start().await;
    provider.enqueue_response("sendMessage", serde_json::json!({"ok": true, "result": {"message_id": 77}}));
    let api_base = crate::test_channel_provider::url(
        &provider.token,
        &format!("https://api.telegram.org/bot{}", provider.token),
    );
    let surface = TelegramStatus {
        http: reqwest::Client::new(),
        api_base,
        chat_id: 42,
        thread_id: None,
    };
    let p = ChannelThinking::new("telegram", false, Lang::ZhTw, Some(Arc::new(surface)));
    run(&p, ShowThinking::Summary).await;
    let reqs = provider.requests();
    let sends: Vec<_> = reqs.iter().filter(|r| r.path.ends_with("/sendMessage")).collect();
    assert_eq!(sends.len(), 1, "exactly one status message: {reqs:?}");
    let last = reqs.last().unwrap();
    assert!(last.path.ends_with("/editMessageText"), "{reqs:?}");
    assert_eq!(last.body["message_id"], 77);
    assert_eq!(last.body["parse_mode"], "HTML");
    let text = last.body["text"].as_str().unwrap();
    assert!(text.starts_with("💭 思考了"), "{text}");
    assert!(text.contains("<blockquote expandable>先比對兩份報表〔已遮蔽·EMAIL〕</blockquote>"), "{text}");
}

#[tokio::test]
async fn telegram_status_audience_requests_carry_no_thinking_text() {
    let provider = TestChannelProvider::start().await;
    provider.enqueue_response("sendMessage", serde_json::json!({"ok": true, "result": {"message_id": 5}}));
    let api_base = crate::test_channel_provider::url(
        &provider.token,
        &format!("https://api.telegram.org/bot{}", provider.token),
    );
    let surface = TelegramStatus {
        http: reqwest::Client::new(),
        api_base,
        chat_id: -100,
        thread_id: Some(9),
    };
    let p = ChannelThinking::new("telegram", true, Lang::ZhTw, Some(Arc::new(surface)));
    run(&p, ShowThinking::Status).await;
    let reqs = provider.requests();
    assert!(!reqs.is_empty());
    for r in &reqs {
        let body = r.body.to_string();
        assert!(!body.contains("先比對"), "no thinking text for a timer-only audience: {body}");
    }
    assert_eq!(reqs[0].body["message_thread_id"], 9);
}

#[tokio::test]
async fn discord_status_disables_mentions_and_uses_a_spoiler() {
    let provider = TestChannelProvider::start().await;
    provider.enqueue_response("/messages", serde_json::json!({"id": "900"}));
    let surface = DiscordStatus {
        http: reqwest::Client::new(),
        token: provider.token.clone(),
        channel_id: "c1".into(),
    };
    let p = ChannelThinking::new("discord", false, Lang::ZhTw, Some(Arc::new(surface)));
    run(&p, ShowThinking::Summary).await;
    let reqs = provider.requests();
    assert_eq!(reqs.iter().filter(|r| r.path.ends_with("/channels/c1/messages")).count(), 1, "{reqs:?}");
    let last = reqs.last().unwrap();
    assert!(last.path.ends_with("/channels/c1/messages/900"), "{reqs:?}");
    assert_eq!(last.body["allowed_mentions"]["parse"], serde_json::json!([]));
    let content = last.body["content"].as_str().unwrap();
    assert!(content.ends_with(&format!("||{SECRET_FREE_SUMMARY}||")), "{content}");
}

#[tokio::test]
async fn slack_status_uses_a_context_block_in_the_thread() {
    let provider = TestChannelProvider::start().await;
    provider.enqueue_response("chat.postMessage", serde_json::json!({"ok": true, "ts": "171.1"}));
    let surface = SlackStatus::new(
        reqwest::Client::new(),
        provider.token.clone(),
        "C1".into(),
        Some("170.0".into()),
    );
    let p = ChannelThinking::new("slack", false, Lang::En, Some(Arc::new(surface)));
    run(&p, ShowThinking::Summary).await;
    let reqs = provider.requests();
    assert_eq!(reqs.iter().filter(|r| r.path.ends_with("chat.postMessage")).count(), 1, "{reqs:?}");
    assert_eq!(reqs[0].body["thread_ts"], "170.0");
    let last = reqs.last().unwrap();
    assert!(last.path.ends_with("chat.update"), "{reqs:?}");
    assert_eq!(last.body["ts"], "171.1");
    assert_eq!(last.body["blocks"][1]["type"], "context");
    assert!(last.body["text"].as_str().unwrap().starts_with("💭 Thought for"));
}

#[tokio::test]
async fn thinking_status_revocation_blocks_post_and_edit_but_allows_owned_cleanup() {
    use crate::channel_reply::entry_gate_test_helpers::{bind_and_require_fixture_route, owned_channel};
    use crate::channel_routes::{TurnStatus, bind_turn_status};
    use crate::thinking::channel_status::RoutedStatusSurface;
    use duduclaw_mcp_boundary::io_authority;
    use std::sync::atomic::{AtomicBool, Ordering};

    let (home, ctx, _runtime, _calls) =
        owned_channel(duduclaw_core::types::RuntimeType::Codex).await;
    let ctx = Arc::new(ctx);
    let conversation = "slack:thread:C1:170.0";
    let sender = "U1";
    let route = bind_and_require_fixture_route(
        &ctx, "slack", "status-bot", conversation, sender, "worker",
    ).await;
    let isolation_live = Arc::new(AtomicBool::new(true));
    let turn = io_authority::scope(
        crate::isolation_io_test_support::context(isolation_live.clone()),
        TurnStatus::new(ctx.clone(), Some(route.clone()), conversation, sender, None),
    ).await;
    let provider = TestChannelProvider::start().await;
    let surface = || RoutedStatusSurface {
        inner: SlackStatus::new(
            reqwest::Client::new(), provider.token.clone(), "C1".into(), Some("170.0".into()),
        ),
        turn: turn.clone(),
    };
    let status = surface();
    let pending_status = surface();
    let view = StatusView { done: false, seconds: 1, line: None, summary: None, lang: Lang::En };

    assert_eq!(status.post(&view).await, PostOutcome::Failed);
    assert!(provider.requests().is_empty());
    let session = route.session_id();
    let opened = route.open_turn_session(&ctx, conversation).await.unwrap();
    turn.scope(async { bind_turn_status(&route, &session, &opened.created_at) }).await;

    provider.enqueue_response("chat.postMessage", json!({"ok": true, "ts": "171.1"}));
    provider.enqueue_response("chat.postMessage", json!({"ok": true, "ts": "171.2"}));
    assert_eq!(status.post(&view).await, PostOutcome::Posted("171.1".into()));
    let other_status = surface();
    assert_eq!(other_status.post(&view).await, PostOutcome::Posted("171.2".into()));
    status.edit("171.1", &view).await;
    assert_eq!(provider.requests().len(), 3);
    assert!(provider.requests()[2].path.ends_with("chat.update"));

    duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap()
        .unbind_channel_identity("slack", sender).unwrap();
    assert_eq!(pending_status.post(&view).await, PostOutcome::Failed);
    status.edit("171.1", &view).await;
    status.delete("171.2").await;
    assert_eq!(provider.requests().len(), 3);

    status.delete("171.1").await;
    status.delete("171.1").await;
    isolation_live.store(false, Ordering::SeqCst);
    other_status.delete("171.2").await;
    let requests = provider.requests();
    assert_eq!(requests.len(), 4);
    assert!(requests[3].path.ends_with("chat.delete"));
    assert_eq!(requests[3].body, json!({"channel": "C1", "ts": "171.1"}));
}
