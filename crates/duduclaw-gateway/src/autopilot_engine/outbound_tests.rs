use super::*;
use crate::conversation_ledger::delivery::tests::{seed, notices};
use crate::test_channel_provider::TestChannelProvider;

fn engine(home: &Path) -> AutopilotEngine {
    let (_, rx) = tokio::sync::broadcast::channel(4);
    AutopilotEngine::new(home.into(), Arc::new(AutopilotStore::open(home).unwrap()),
        Arc::new(TaskStore::open(home).unwrap()), None, rx)
}

fn assert_review(home: &Path) {
    let conn = rusqlite::Connection::open(home.join("sessions.db")).unwrap();
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM routed_background_review_v1 WHERE kind='autopilot.notify' AND source_ref='autopilot'",
        [], |row| row.get(0),
    ).unwrap();
    assert_eq!(count, 1);
    assert!(notices(home).is_empty());
}

#[tokio::test]
async fn notify_records_success_but_not_failure_takeover_or_disabled_history() {
    for mode in ["success", "failure", "takeover", "disabled"] {
        let home = tempfile::tempdir().unwrap();
        let provider = TestChannelProvider::start().await;
        std::fs::write(home.path().join("config.toml"), format!(
            "[channels]\ntelegram_bot_token={:?}\nrecord_outbound_notices={}\n", provider.token, mode != "disabled")).unwrap();
        seed(home.path(), "bot", "telegram:42").await;
        if mode == "failure" { provider.enqueue_response("sendMessage", serde_json::json!({"__status":403,"ok":false})); }
        if mode == "takeover" {
            duduclaw_core::takeover_state::begin(home.path(), &duduclaw_core::takeover_state::BeginRequest {
                conversation: "telegram:42".into(), agent_id: "bot".into(), holder_user_id: "99".into(), holder_display: "Manager".into(),
            }, &duduclaw_core::takeover_state::TakeoverConfig::default(), chrono::Utc::now()).unwrap();
        }
        let error = engine(home.path()).send_notify("telegram", "42", "進度🙂").await.unwrap_err();
        assert_eq!(error, crate::session::routed_takeover::BACKGROUND_REVIEW, "{mode}");
        assert!(provider.requests().is_empty(), "{mode}");
        assert_review(home.path());

        // A completed receipt can still be recorded by the history layer
        // against a supported landing, independently of an unverified push.
        if mode == "takeover" {
            continue;
        }
        seed(home.path(), "bot", "discord:42").await;
        let landing = crate::conversation_ledger::resolve_landing(
            home.path(), "discord", "42", None, None, "bot", None,
        ).await.ok();
        assert_eq!(landing.is_none(), mode == "disabled");
        let receipt = crate::conversation_ledger::delivery::record_delivery(
            home.path(), landing.as_ref(), "discord",
            crate::session_notice::NoticeKind::EmployeeNotice, "autopilot", "",
            async {
                if mode == "failure" { Err("provider failure") } else { Ok("進度🙂".into()) }
            },
        ).await;
        assert_eq!(receipt.is_ok(), mode != "failure", "{mode}");
        let rows = notices(home.path());
        assert_eq!(rows.len(), usize::from(mode == "success"), "{mode}");
        if mode == "success" {
            assert_eq!(rows[0].0, "discord:42");
            assert_eq!(rows[0].1, "employee_notice");
            assert!(rows[0].2.contains("source=\"autopilot\""));
            assert_eq!(crate::session_notice::strip_envelope(&rows[0].2), "進度🙂");
        }
    }
}

#[tokio::test]
async fn notify_agent_candidate_records_in_its_bucket_and_partial_never_falls_back() {
    let home = tempfile::tempdir().unwrap();
    let provider = TestChannelProvider::start().await;
    let fallback = TestChannelProvider::start().await;
    for (agent, token) in [("a", &provider.token), ("b", &fallback.token)] {
        let dir = home.path().join("agents").join(agent);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent.toml"), format!("[channels.telegram]\nbot_token={token:?}\n")).unwrap();
    }
    std::fs::write(home.path().join("config.toml"), "[channels]\n").unwrap();
    seed(home.path(), "a", "telegram:42#agent:a").await;
    seed(home.path(), "b", "telegram:42#agent:b").await;
    provider.enqueue_response("sendMessage", serde_json::json!({"ok":true,"result":{}}));
    provider.enqueue_response("sendMessage", serde_json::json!({"__status":403,"ok":false}));
    let error = engine(home.path()).send_notify("telegram", "42", &"a".repeat(6000)).await.unwrap_err();
    assert_eq!(error, crate::session::routed_takeover::BACKGROUND_REVIEW);
    assert!(provider.requests().is_empty());
    assert!(fallback.requests().is_empty());
    assert_review(home.path());
}
