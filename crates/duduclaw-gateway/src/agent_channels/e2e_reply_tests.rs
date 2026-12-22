//! B11 follow-up (review H1/M1–M3): answers that leave the reply pipeline
//! later — delegated sub-agent answers, reminders, messages sent by a tool,
//! sends with no explicit sender — reach the right chat through the bot / app
//! the conversation came in through.

use std::time::Duration;

use serde_json::json;

use super::e2e_gchat_tests as gchat;
use super::e2e_tests::{FakeTelegramServer, telegram_section};

fn reply_texts(sent: &[(String, serde_json::Value)]) -> Vec<(String, String)> {
    sent.iter()
        .filter(|(m, _)| m == "sendMessage")
        .map(|(_, b)| {
            (
                b["chat_id"]
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| b["chat_id"].to_string()),
                b["text"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect()
}

fn seed_sales_callback(home: &std::path::Path, id: &str, result: &str) {
    crate::message_queue::MessageQueue::open(home).unwrap();
    let queue = rusqlite::Connection::open(home.join("message_queue.db")).unwrap();
    queue.execute(
        "INSERT INTO message_queue (id, sender, target, payload, status, response, created_at,
         completed_at, reply_channel, origin_agent, sender_agent)
         VALUES (?1, 'sales', 'hr', '請假流程', 'done', ?2, '2026-10-23T00:00:00Z',
                 '2026-10-23T00:01:00Z', 'telegram:555', 'sales', 'sales')",
        rusqlite::params![id, result],
    ).unwrap();
    queue.execute(
        "INSERT INTO delegation_callbacks (message_id, agent_id, channel_type, channel_id,
         thread_id, created_at, sender_agent)
         VALUES (?1, 'sales', 'telegram', '555', NULL, '2026-10-23T00:00:00Z', 'sales')",
        [id],
    ).unwrap();
}

fn assert_sales_callback_held(home: &std::path::Path, id: &str, result: &str) {
    let queue = rusqlite::Connection::open(home.join("message_queue.db")).unwrap();
    let intact: i64 = queue.query_row(
        "SELECT COUNT(*) FROM message_queue AS q JOIN delegation_callbacks AS c ON c.message_id=q.id
         WHERE q.id=?1 AND q.sender='sales' AND q.target='hr' AND q.payload='請假流程'
           AND q.status='done' AND q.response=?2 AND q.reply_channel='telegram:555'
           AND q.origin_agent='sales' AND q.sender_agent='sales' AND q.retry_count=0
           AND q.completed_at='2026-10-23T00:01:00Z'
           AND c.agent_id='sales' AND c.channel_type='telegram' AND c.channel_id='555'
           AND c.thread_id IS NULL AND c.sender_agent='sales' AND c.retry_count=0
           AND c.created_at='2026-10-23T00:00:00Z'",
        rusqlite::params![id, result], |row| row.get(0),
    ).unwrap();
    assert_eq!(intact, 1, "{id}: original result and callback must remain intact");
    let sessions = rusqlite::Connection::open(home.join("sessions.db")).unwrap();
    let review: i64 = sessions.query_row(
        "SELECT COUNT(*) FROM routed_background_review_v1
         WHERE kind='dispatcher.callback' AND source_ref=?1 AND length(destination_hash)>0",
        [id], |row| row.get(0),
    ).unwrap();
    assert_eq!(review, 1, "{id}: exactly one addressed review reference");
}

#[test]
fn delivery_addresses_never_carry_the_employee_bucket() {
    assert_eq!(
        crate::chat_commands::source_from_session("telegram:555#agent:sales"),
        ("telegram".to_string(), "555".to_string())
    );
    assert_eq!(
        crate::decision_notify::parse_origin("googlechat:spaces/AAA#agent:sales"),
        Some(("googlechat".to_string(), "spaces/AAA".to_string()))
    );
    assert_eq!(
        crate::decision_notify::parse_origin("telegram:-100:7#agent:hr"),
        Some(("telegram".to_string(), "-100".to_string()))
    );
}

#[tokio::test]
async fn reply_sender_follows_only_the_origin_conversation() {
    let got = crate::claude_runner::REPLY_CHANNEL
        .scope(
            "telegram:555".to_string(),
            crate::claude_runner::REPLY_SENDER.scope("sales".to_string(), async {
                (
                    crate::claude_runner::reply_sender(),
                    crate::claude_runner::reply_sender_for("telegram", "555"),
                    crate::claude_runner::reply_sender_for("telegram", "999"),
                )
            }),
        )
        .await;
    assert_eq!(got.0.as_deref(), Some("sales"));
    assert_eq!(got.1.as_deref(), Some("sales"));
    assert_eq!(got.2, None, "another chat keeps the default bot");
    let bad = crate::claude_runner::REPLY_SENDER
        .scope("../etc".to_string(), async {
            crate::claude_runner::reply_sender()
        })
        .await;
    assert_eq!(bad, None, "only a valid employee id counts");
}

#[tokio::test]
async fn a_delegated_answer_returns_through_the_own_bot_and_into_its_bucket() {
    let home = tempfile::tempdir().unwrap();
    let agents = home.path().join("agents");
    let mut fake = FakeTelegramServer::start().await;
    let own = fake.new_token(7400001);
    let other = fake.new_token(7400002);
    let shared = fake.new_token(7400003);
    use crate::trigger_route::tests::write_agent;
    write_agent(&agents, "dudu", "總機", "@dudu", "main", "");
    write_agent(
        &agents,
        "sales",
        "業務",
        "@sales",
        "specialist",
        &telegram_section(home.path(), &own),
    );
    // The sub-agent has its own bot too; the answer must NOT use it.
    write_agent(
        &agents,
        "hr",
        "人資",
        "@hr",
        "specialist",
        &telegram_section(home.path(), &other),
    );
    std::fs::write(
        home.path().join("config.toml"),
        format!("[channels]\ntelegram_bot_token={shared:?}\n"),
    ).unwrap();
    let sessions = crate::session::SessionManager::new(&home.path().join("sessions.db")).unwrap();
    let histories = [
        ("telegram:555#agent:sales", "sales", "Original parent's history"),
        ("telegram:555#agent:hr", "hr", "Same chat, other employee"),
        ("telegram:999#agent:sales", "sales", "Same employee, other chat"),
        ("telegram:555", "sales", "Shared bucket"),
    ];
    for (bucket, agent, original) in histories {
        sessions.get_or_create(bucket, agent).await.unwrap();
        sessions.append_message(bucket, "user", original, 1).await.unwrap();
    }

    // Keep the historical selector. Positive forwarding is deferred for this release.
    seed_sales_callback(home.path(), "m-own", "請假要提前三天");
    for _ in 0..2 {
        crate::dispatcher::forward_delegation_response(home.path(), "m-own", "請假要提前三天", "hr").await;
        assert_sales_callback_held(home.path(), "m-own", "請假要提前三天");
    }

    // Losing the parent bot must not grant a fallback bot delivery authority.
    write_agent(&agents, "sales", "業務", "@sales", "specialist", "");
    seed_sales_callback(home.path(), "m-gone", "第二則");
    for _ in 0..2 {
        crate::dispatcher::forward_delegation_response(home.path(), "m-gone", "第二則", "hr").await;
        assert_sales_callback_held(home.path(), "m-gone", "第二則");
    }
    assert_sales_callback_held(home.path(), "m-own", "請假要提前三天");
    let queue = rusqlite::Connection::open(home.path().join("message_queue.db")).unwrap();
    let counts: (i64, i64) = queue.query_row(
        "SELECT (SELECT COUNT(*) FROM message_queue), (SELECT COUNT(*) FROM delegation_callbacks)",
        [], |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    assert_eq!(counts, (2, 2), "no retry rows or duplicate callbacks");
    let history_db = rusqlite::Connection::open(home.path().join("sessions.db")).unwrap();
    let counts: (i64, i64) = history_db.query_row(
        "SELECT (SELECT COUNT(*) FROM session_messages),
                (SELECT COUNT(*) FROM routed_background_review_v1)",
        [], |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    assert_eq!(counts, (4, 2), "no extra history or review references");
    for token in [&own, &other, &shared] {
        assert!(fake.state.sent_by(token).is_empty());
    }
    for (bucket, _, original) in histories {
        let history = sessions.get_messages(bucket).await.unwrap();
        assert_eq!(history.len(), 1, "{bucket}");
        assert_eq!(history[0].role, "user", "{bucket}");
        assert_eq!(history[0].content, original, "{bucket}");
    }
    assert!(!home.path().join("channel_failures.jsonl").exists());
}

#[tokio::test]
async fn reminders_and_tool_messages_use_the_origin_bot() {
    let home = tempfile::tempdir().unwrap();
    let agents = home.path().join("agents");
    let mut fake = FakeTelegramServer::start().await;
    let own = fake.new_token(7500001);
    use crate::trigger_route::tests::write_agent;
    write_agent(&agents, "dudu", "總機", "@dudu", "main", "");
    write_agent(
        &agents,
        "sales",
        "業務",
        "@sales",
        "specialist",
        &telegram_section(home.path(), &own),
    );
    let http = reqwest::Client::new();
    crate::reminder_scheduler::send_channel_message_as(
        home.path(),
        &http,
        "telegram",
        "555",
        "提醒：開會",
        Some("sales"),
    )
    .await
    .unwrap();
    assert!(
        reply_texts(&fake.state.sent_by(&own))
            .iter()
            .any(|(c, t)| c == "555" && t.contains("提醒：開會"))
    );
    // An employee without an own bot: error, no silent fallback.
    let err = crate::reminder_scheduler::send_channel_message_as(
        home.path(),
        &http,
        "telegram",
        "555",
        "x",
        Some("dudu"),
    )
    .await
    .unwrap_err();
    assert!(err.contains("own Telegram bot"), "{err}");
    // A legacy reminder (no sender field) still deserialises.
    let legacy: crate::reminder_scheduler::Reminder = serde_json::from_value(json!({
        "id": "r1", "trigger_at": "2026-10-23T00:00:00Z", "channel": "telegram", "chat_id": "555"
    }))
    .unwrap();
    assert_eq!(legacy.sender_agent, None);
}

#[tokio::test]
async fn google_chat_sends_pick_the_app_that_is_in_the_space() {
    let home = tempfile::tempdir().unwrap();
    let agents = home.path().join("agents");
    let fake = gchat::start_fake().await;
    let id = uuid::Uuid::new_v4().simple().to_string();
    let email = format!("app-r-{id}@p0-test.iam.gserviceaccount.com");
    let shared_email = format!("shared-{id}@p0-test.iam.gserviceaccount.com");
    use crate::trigger_route::tests::write_agent;
    write_agent(&agents, "dudu", "總機", "@dudu", "main", "");
    let sa = gchat::service_account(&fake, &email);
    write_agent(
        &agents,
        "sales",
        "業務",
        "@sales",
        "specialist",
        &gchat::googlechat_section(home.path(), "666666666", &sa),
    );
    // A shared app is configured as well.
    let shared = gchat::service_account(&fake, &shared_email);
    let enc = crate::config_crypto::encrypt_value(&shared, home.path()).unwrap();
    std::fs::write(
        home.path().join("config.toml"),
        format!("[channels]\ngooglechat_project_number = \"777777777\"\ngooglechat_service_account_json_enc = \"{enc}\"\n"),
    )
    .unwrap();
    let ctx = super::e2e_tests::reply_ctx(home.path()).await;
    super::e2e_seam::arm(home.path());
    let app = crate::googlechat_agents::router(ctx.clone());
    let event = gchat::message_event("spaces/OWNONLY", "hi");
    let session = "googlechat:spaces/OWNONLY:thread:spaces/OWNONLY/threads/T";
    gchat::install_googlechat_routes(home.path(), &[(&email, session, "sales")]);
    let route = crate::channel_routes::admit(&ctx, "googlechat", &email, session, "users/42").await.unwrap();
    assert!(route.matches("googlechat", &email, session, "users/42"));
    assert!(route.current(&ctx).await);
    assert_eq!(route.agent(), "sales");
    assert!(crate::channel_routes::admit(&ctx, "googlechat", &shared_email, session, "users/42").await.is_none());
    assert_eq!(
        gchat::post(&app, "sales", Some(&gchat::chat_jwt("777777777")), &event).await,
        axum::http::StatusCode::UNAUTHORIZED,
    );
    assert!(super::e2e_seam::take_attendance(home.path()).is_empty());
    assert_eq!(
        gchat::post(&app, "sales", Some(&gchat::chat_jwt("666666666")), &event).await,
        axum::http::StatusCode::OK
    );
    let own_bearer = format!("Bearer tok-{email}");
    gchat::wait_text(&fake, &own_bearer, "OWN_BOT_REPLY").await;

    // A send with no explicit sender (approval card, goal progress, cron)
    // into that space goes through the app that is a member: sales' app.
    crate::googlechat::send_text_to_space(home.path(), "spaces/OWNONLY", "審批通知")
        .await
        .unwrap();
    gchat::wait_text(&fake, &own_bearer, "審批通知").await;
    // A space never seen through an own app keeps the shared app.
    crate::googlechat::send_text_to_space(home.path(), "spaces/OTHER", "共用通知")
        .await
        .unwrap();
    gchat::wait_text(&fake, &format!("Bearer tok-{shared_email}"), "共用通知").await;

    // M1: the employee's app is configured but unusable ⇒ error, not the
    // shared app.
    let broken = "[channels.googlechat]\nproject_number = \"666666666\"\nservice_account_json_enc = \"not-ciphertext\"\n";
    write_agent(&agents, "sales", "業務", "@sales", "specialist", broken);
    crate::googlechat_agents::forget("sales");
    let err = crate::googlechat::send_text_to_space_as(
        home.path(),
        Some("sales"),
        "spaces/OWNONLY",
        "不應送出",
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("could not be loaded"), "{err}");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !gchat::texts_with_bearer(&fake, &format!("Bearer tok-{shared_email}"))
            .iter()
            .any(|t| t.contains("不應送出")),
        "no silent fallback to the shared app"
    );
}
