use super::*;
use crate::owner_ask::{config::TimeoutAction, route::{AskArguments, Kind, ResolvedTurn},
    state::{Answer, VerifiedAnswer}, store::{Ask, Store}};

struct Fixture {
    home: tempfile::TempDir,
    db: Arc<UserDb>,
    ctx: UserContext,
    store: Store,
    handler: MethodHandler,
}

impl Fixture {
    async fn new() -> Self {
        let home = crate::fs_safe::private_test_home().unwrap();
        std::fs::write(home.path().join("config.toml"), "[owner_ask]\ntimeout_action='default'\n").unwrap();
        for agent in ["visible", "hidden", "empty"] {
            crate::trigger_route::tests::write_agent(&home.path().join("agents"), agent, agent, "", "worker", "");
        }
        let db = Arc::new(UserDb::new(&home.path().join("users.db")).unwrap());
        let user = db.create_user("manager@stats.test", "Manager", "stats-test-password", UserRole::Manager).unwrap();
        db.bind_agent(&user.id, "visible", AccessLevel::Viewer).unwrap();
        db.bind_agent(&user.id, "empty", AccessLevel::Viewer).unwrap();
        let mut ctx = db.live_user_context(&user.id).unwrap().unwrap();
        ctx.origin = duduclaw_auth::acl::ContextOrigin::DashboardSession;
        let store = Store::open(home.path()).unwrap();
        let handler = MethodHandler::new(home.path().into()).await;
        handler.set_user_db(db.clone(), Arc::new(JwtConfig::new(b"stats-test-secret-at-least-32-bytes-long"))).await;
        Self { home, db, ctx, store, handler }
    }

    fn ask(&self, agent: &str, turn: &str, at: DateTime<Utc>) -> Ask {
        self.store.create(&ResolvedTurn { agent_id: agent.into(), turn_id: turn.into(), kind: Kind::Goal,
            ref_id: "goal".into(), session_id: Some("stats-session".into()),
            owner_user_id: Some(self.ctx.user_id.clone()), execution_source: None },
            &AskArguments { question: "Which?".into(), options: vec!["A".into(), "B".into()],
                default_option: 0, wait_mins: Some(5) }, None, at).unwrap()
    }

    fn answer(&self, ask: &Ask, answer: Answer, after_ms: i64) {
        self.store.answer(&ask.id, VerifiedAnswer { by: &self.ctx.user_id, surface: "dashboard", answer,
            elsewhere: false }, DateTime::from_timestamp_millis(ask.asked_at + after_ms).unwrap()).unwrap().unwrap();
    }

    async fn stats(&self, ctx: &UserContext, range: &str) -> WsFrame {
        // Exercise the existing namespace route, including stats admission.
        self.handler.handle("owner_asks.stats", json!({"range":range}), ctx).await
    }
}

fn payload(frame: WsFrame) -> Value {
    match frame {
        WsFrame::Response { ok: true, payload: Some(value), .. } => value,
        other => panic!("expected stats response: {other:?}"),
    }
}

#[tokio::test]
async fn stats_rates_computed_per_definition() {
    let f = Fixture::new().await;
    let at = Utc::now() - ChronoDuration::hours(1);
    for (turn, answer, ms) in [("default", Answer::Option(0), 1000),
        ("other", Answer::Option(1), 3000), ("text", Answer::Text("Custom".into()), 9000)] {
        let ask = f.ask("visible", turn, at);
        f.answer(&ask, answer, ms);
    }
    let timeout = f.ask("visible", "timeout", at);
    assert_eq!(timeout.timeout_action, TimeoutAction::Default);
    f.store.timeout(&timeout.id, at + ChronoDuration::minutes(6)).unwrap().unwrap();
    let paused = f.ask("visible", "pause", at);
    std::fs::write(f.home.path().join("config.toml"), "[owner_ask]\ntimeout_action='pause'\n").unwrap();
    f.store.timeout(&paused.id, at + ChronoDuration::minutes(6)).unwrap().unwrap();
    f.ask("visible", "pending", at);
    let cancelled = f.ask("visible", "cancelled", at);
    f.store.cancel(&cancelled.id, Utc::now()).unwrap();
    let older = f.ask("visible", "older", at - ChronoDuration::days(10));
    f.answer(&older, Answer::Option(0), 11000);
    f.ask("visible", "excluded", at - ChronoDuration::days(40));
    let data = payload(f.stats(&f.ctx, "7d").await);
    let stats = &data["agents"][0];
    assert_eq!(stats["asked"], 7);
    assert_eq!(stats["answered"], 3);
    assert_eq!(stats["answer_rate"], 3.0 / 5.0);
    assert_eq!(stats["default_pick_rate"], 0.5);
    assert_eq!(stats["timeout_default"], 1);
    assert_eq!(stats["timeout_default_rate"], 1.0 / 5.0);
    assert_eq!(stats["timeout_paused"], 1);
    assert_eq!(stats["median_answer_ms"], 3000.0);
    assert_eq!(data["agents"][1]["answer_rate"], Value::Null);
    assert_eq!(data["agents"][1]["median_answer_ms"], Value::Null);
    let thirty = payload(f.stats(&f.ctx, "30d").await);
    assert_eq!(thirty["agents"][0]["asked"], 8);
    assert_eq!(thirty["agents"][0]["median_answer_ms"], 6000.0);
    assert!(matches!(f.stats(&f.ctx, "all").await, WsFrame::Response { ok: false, .. }));
    f.store.purge_session("stats-session").unwrap();
    let purged = payload(f.stats(&f.ctx, "7d").await);
    assert_eq!(purged["agents"][0]["asked"], 7);
    assert_eq!(purged["agents"][0]["median_answer_samples"], 0);
}

#[tokio::test]
async fn stats_filtered_to_visible_agents() {
    let f = Fixture::new().await;
    f.ask("visible", "first", Utc::now());
    f.ask("hidden", "second", Utc::now());
    let data = payload(f.stats(&f.ctx, "7d").await);
    assert_eq!(data["agents"].as_array().unwrap().len(), 2);
    assert!(!data.to_string().contains("hidden"));
    // An old connection cannot retain a binding that was revoked in users.db.
    f.db.unbind_agent(&f.ctx.user_id, "visible").unwrap();
    let data = payload(f.stats(&f.ctx, "7d").await);
    assert_eq!(data["agents"].as_array().unwrap().len(), 1);
    assert_eq!(data["agents"][0]["agent_id"], "empty");
    std::fs::write(f.home.path().join("config.toml"), "[owner_ask]\nenabled=false\n").unwrap();
    let data = payload(f.stats(&f.ctx, "7d").await);
    assert_eq!(data, json!({"enabled":false,"agents":[]}));
}

#[tokio::test]
async fn stats_member_key_rejected() {
    let f = Fixture::new().await;
    for ctx in [UserContext { member_key_id: Some("key".into()), ..f.ctx.clone() },
        UserContext { origin: duduclaw_auth::acl::ContextOrigin::MemberKey, ..f.ctx.clone() },
        UserContext::admin_fallback()] {
        assert!(matches!(f.stats(&ctx, "7d").await, WsFrame::Response { ok: false, .. }));
    }
    // Existing answer route remains registered; this call reaches its identity gate.
    let ctx = UserContext { member_key_id: Some("key".into()), ..f.ctx.clone() };
    assert!(matches!(f.handler.handle("owner_asks.answer", json!({"id":"unknown","picked_index":0}), &ctx).await,
        WsFrame::Response { ok: false, .. }));
}
