use crate::test_channel_provider::TestChannelProvider;
use crate::telegram_send::{Format, Options};
use serde_json::json;
use std::path::Path;

const TABLE: &str = "Before\n\n| Name | Detail |\n| --- | --- |\n| 貓 | 完整內容 & <safe> |\n\nAfter";

fn configure(home: &Path, style: &str) {
    std::fs::write(home.join("config.toml"), format!("[channels]\ntelegram_table_format = '{style}'\n")).unwrap();
}

async fn deliver(provider: &TestChannelProvider, home: &Path, text: &str, scheduled: bool) {
    let client = reqwest::Client::new();
    let base = crate::telegram::telegram_poll_api_base(&provider.token);
    if scheduled {
        let mut options = Options::new(home, "notify", "rich-test");
        options.thread = Some(12);
        options.reply_to = Some(34);
        options.markup = Some(json!({"inline_keyboard":[[{"text":"Continue","callback_data":"continue"}]]}));
        crate::telegram_send::send(&client, &base, "-123", text, Format::MarkdownHtml, options).await.unwrap();
    } else {
        assert!(crate::telegram::send_reply_markdown(&client, &base, -123, text, Some(12), Some(34),
            Some(json!({"inline_keyboard":[[{"text":"Continue","callback_data":"continue"}]]})), home, None).await);
    }
}

pub(crate) async fn check_rich_sent_when_table(scheduled: bool) {
    let provider = TestChannelProvider::start().await;
    let home = tempfile::tempdir().unwrap();
    configure(home.path(), "rich");
    deliver(&provider, home.path(), TABLE, scheduled).await;
    let requests = provider.requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].path.ends_with("/sendRichMessage"));
    assert_eq!(requests[0].body["rich_message"], json!({"markdown":TABLE}));
    assert_eq!(requests[0].body["chat_id"], "-123");
    assert!(requests[0].body.get("text").is_none());
    assert!(requests[0].body.get("parse_mode").is_none());
}

pub(crate) async fn check_rejected_falls_back_to_list(scheduled: bool) {
    // Both HTTP errors and Bot API errors inside a 200 envelope must fallback.
    for (status, code) in [(400, 400), (403, 403), (200, 400), (500, 500)] {
        let provider = TestChannelProvider::start().await;
        provider.enqueue_response("sendRichMessage", json!({"__status":status,"ok":false,"error_code":code,
            "description":format!("rejected secret payload {TABLE}")}));
        let home = tempfile::tempdir().unwrap();
        configure(home.path(), "rich");
        deliver(&provider, home.path(), TABLE, scheduled).await;
        let requests = provider.requests();
        assert_eq!(requests.len(), 2);
        assert!(requests[0].path.ends_with("/sendRichMessage"));
        assert!(requests[1].path.ends_with("/sendMessage"));
        assert_eq!(requests[1].body["parse_mode"], "HTML");
        let html = requests[1].body["text"].as_str().unwrap();
        assert!(html.contains("<b>Name: 貓</b>"));
        assert!(html.contains("完整內容 &amp; &lt;safe&gt;"));
        assert!(html.contains("Before") && html.contains("After"));
        assert!(!html.contains("<pre>"));
        let record = std::fs::read_to_string(home.path().join("channel_failures.jsonl")).unwrap();
        assert!(!record.contains("secret payload") && !record.contains("完整內容"));
        let record: serde_json::Value = serde_json::from_str(record.trim()).unwrap();
        assert_eq!(record["event"], "telegram_send_failed");
        assert_eq!(record["failure_kind"], "rich_rejected");
    }
}

pub(crate) async fn check_no_table_uses_html(scheduled: bool) {
    let provider = TestChannelProvider::start().await;
    let home = tempfile::tempdir().unwrap();
    configure(home.path(), "rich");
    deliver(&provider, home.path(), "**Hello** & goodbye", scheduled).await;
    let requests = provider.requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].path.ends_with("/sendMessage"));
    assert_eq!(requests[0].body["parse_mode"], "HTML");
    assert_eq!(requests[0].body["text"], "<b>Hello</b> &amp; goodbye");
}

pub(crate) async fn check_thread_and_reply_preserved(scheduled: bool) {
    for rejected in [false, true] {
        let provider = TestChannelProvider::start().await;
        if rejected {
            provider.enqueue_response("sendRichMessage", json!({"__status":400,"ok":false}));
        }
        let home = tempfile::tempdir().unwrap();
        configure(home.path(), "rich");
        deliver(&provider, home.path(), TABLE, scheduled).await;
        for request in provider.requests() {
            assert_eq!(request.body["message_thread_id"], 12);
            assert_eq!(request.body["reply_parameters"], json!({"message_id":34}));
            assert_eq!(request.body["reply_markup"]["inline_keyboard"][0][0]["callback_data"], "continue");
        }
    }
}

pub(crate) async fn check_group_buffer_records_source(scheduled: bool) {
    let provider = TestChannelProvider::start().await;
    provider.enqueue_response("sendRichMessage", json!({"ok":true,"result":{"message_id":345}}));
    let fixture = crate::decision_notify::native_loop_fixture::NativeCuFixture::new("telegram-rich-buffer").await;
    configure(fixture.home.path(), "rich");
    crate::group_context::set(fixture.home.path(), &crate::group_context::GroupConfig {
        channel:"telegram".into(), group_id:"-123".into(), scope_id:"global".into(), max_messages:50, max_age_hours:24,
    }).unwrap();
    let turn = crate::channel_reply::group_buffer::GroupTurn::capture(&fixture.ctx, true, "telegram", "global",
        "-123", Some("12"), "inbound", "u1", "Alice", "Question").await;
    let ((), accepted) = crate::telegram_send::track_delivered(
        turn.delivery(&fixture.ctx, None, Some("12")).scope(deliver(&provider, fixture.home.path(), TABLE, scheduled))
    ).await;
    let rows = crate::group_context::read(fixture.home.path(), "telegram", "-123", Some("12"), 50, None).unwrap();
    let reply = rows.iter().find(|row| row.direction == "bot_reply").unwrap();
    assert_eq!(reply.message_id, "345");
    assert_eq!(reply.text, crate::markdown_render::untrusted_preview("telegram", TABLE, TABLE.chars().count()));
    assert!(reply.text.contains("完整內容") && reply.text.contains("After"));
    assert_ne!(reply.text, "[文字回覆]");
    assert_eq!(accepted, reply.text);
}

#[tokio::test]
async fn rich_sent_when_table() { check_rich_sent_when_table(false).await; }
#[tokio::test]
async fn rejected_falls_back_to_list() { check_rejected_falls_back_to_list(false).await; }
#[tokio::test]
async fn no_table_uses_html() { check_no_table_uses_html(false).await; }
#[tokio::test]
async fn thread_and_reply_preserved() { check_thread_and_reply_preserved(false).await; }
#[tokio::test]
async fn group_buffer_records_source() { check_group_buffer_records_source(false).await; }

#[tokio::test]
async fn settings_and_rich_limits_select_list_or_pre() {
    for (style, text, pre) in [
        ("list", TABLE.to_owned(), false), ("pre", TABLE.to_owned(), true),
        ("rich", format!("| {} |\n| {} |\n| {} |", vec!["Column";21].join(" | "),
            vec!["---";21].join(" | "), vec!["Value";21].join(" | ")), false),
    ] {
        let provider = TestChannelProvider::start().await;
        let home = tempfile::tempdir().unwrap();
        configure(home.path(), style);
        for scheduled in [false, true] { deliver(&provider, home.path(), &text, scheduled).await; }
        for request in provider.requests() {
            assert!(request.path.ends_with("/sendMessage"));
            assert_eq!(request.body["text"].as_str().unwrap().contains("<pre>"), pre);
        }
    }
}

#[tokio::test]
async fn rich_sends_whole_unicode_table_before_html_byte_budget() {
    let source = format!("| Name | Value |\n| --- | --- |\n| 貓 | {} |", "完整內容".repeat(6000));
    assert!(source.len() > 15 * crate::channel_format::limits::TELEGRAM_MESSAGE);
    assert!(source.chars().count() < 32_768);
    for scheduled in [false, true] {
        let provider = TestChannelProvider::start().await;
        let home = tempfile::tempdir().unwrap();
        configure(home.path(), "rich");
        deliver(&provider, home.path(), &source, scheduled).await;
        let requests = provider.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].body["rich_message"]["markdown"], source);
    }
}

#[tokio::test]
async fn malformed_rich_response_falls_back_without_reflecting_body() {
    for scheduled in [false, true] {
        let provider = TestChannelProvider::start().await;
        provider.enqueue_response("sendRichMessage", json!({"__raw":"not JSON: secret reflected payload"}));
        let home = tempfile::tempdir().unwrap();
        configure(home.path(), "rich");
        deliver(&provider, home.path(), TABLE, scheduled).await;
        let requests = provider.requests();
        assert_eq!(requests.len(), 2);
        assert!(requests[1].path.ends_with("/sendMessage"));
        let record = std::fs::read_to_string(home.path().join("channel_failures.jsonl")).unwrap();
        assert!(!record.contains("secret reflected payload"));
    }
}
