use super::*;
use crate::conversation_ledger::delivery::tests::{seed, notices};
use crate::test_channel_provider::TestChannelProvider;

fn engine(home: &Path) -> AutopilotEngine {
    let (_, rx) = tokio::sync::broadcast::channel(4);
    AutopilotEngine::new(home.into(), Arc::new(AutopilotStore::open(home).unwrap()),
        Arc::new(TaskStore::open(home).unwrap()), None, rx)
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
        let result = engine(home.path()).send_notify("telegram", "42", "進度🙂").await;
        assert_eq!(result.is_ok(), matches!(mode, "success" | "disabled"), "{mode}");
        let rows = notices(home.path());
        assert_eq!(rows.len(), usize::from(mode == "success"), "{mode}");
        if mode == "success" {
            assert_eq!(rows[0].1, "employee_notice");
            assert!(rows[0].2.contains("source=\"autopilot\""));
            assert!(rows[0].2.contains("進度🙂"));
            assert_eq!(crate::session_notice::strip_envelope(&rows[0].2), "〔由 autopilot 送出〕\n進度🙂");
        }
        if mode == "takeover" { assert!(provider.requests().is_empty()); }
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
    assert!(engine(home.path()).send_notify("telegram", "42", &"a".repeat(6000)).await.is_err());
    assert!(fallback.requests().is_empty());
    let rows = notices(home.path());
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "telegram:42#agent:a");
    assert!(rows[0].2.contains("from=\"a\""));
    assert_eq!(crate::session_notice::strip_envelope(&rows[0].2), provider.requests()[0].body["text"].as_str().unwrap());
}
