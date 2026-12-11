use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use duduclaw_knowledge::requester::RequesterIdentity;

#[derive(Default)]
struct TestBackend { asks: AtomicUsize, fail: bool }

impl Backend for TestBackend {
    fn available(&self, _: &ResolvedTurn) -> bool { true }
    fn ask<'a>(&'a self, _: ResolvedTurn, _: AskArguments)
        -> Pin<Box<dyn Future<Output = Result<String, ()>> + Send + 'a>> {
        Box::pin(async move {
            self.asks.fetch_add(1, Ordering::SeqCst);
            if self.fail { Err(()) } else { Ok("question-1".into()) }
        })
    }
}

struct Fixture {
    _home: crate::fs_safe::GatewayTestHome,
    state: Arc<RouteState>,
    backend: Arc<TestBackend>,
    agent: String,
    key: String,
    identity: Vec<u8>,
}

impl Fixture {
    fn new() -> Self {
        // Durable-route tests open sessions.db through the secure existing-store opener,
        // which on Windows needs a protected home boundary.
        let home = crate::fs_safe::gateway_test_home();
        let agent = format!("owner-ask-{}", uuid::Uuid::new_v4().simple());
        let dir = home.path().join("agents").join(&agent);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent.toml"), "[capabilities]\nallowed_tools=['mcp__duduclaw__*']\n").unwrap();
        let identity = duduclaw_core::ensure_identity_key(home.path()).unwrap().to_vec();
        let key = crate::mcp_internal_key::ensure_internal_mcp_key_for_gateway(home.path(),
            "127.0.0.1:18789".parse().unwrap(), true, None).unwrap();
        let backend = Arc::new(TestBackend::default());
        let state = Arc::new(RouteState { home: home.path().into(), backend: Some(backend.clone()),
            replay: ReplayGuard::default(), rate: RateLimiter::default() });
        Self { _home: home, state, backend, agent, key, identity }
    }

    fn signed(&self, agent: &str, request: &Request) -> (HeaderMap, Vec<u8>, String) {
        let body = serde_json::to_vec(request).unwrap();
        let timestamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
            .unwrap().as_secs().to_string();
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let token = duduclaw_core::current_agent_token(&self.state.home, &self.identity, agent).unwrap();
        let signature = duduclaw_core::internal_request_signature(self.key.as_bytes(), agent, &token,
            &timestamp, &nonce, &body);
        let mut headers = HeaderMap::new();
        for (name, value) in [(auth::AGENT_ID_HEADER, agent), (auth::TIMESTAMP_HEADER, timestamp.as_str()),
            (auth::NONCE_HEADER, nonce.as_str()), (auth::SIGNATURE_HEADER, signature.as_str())] {
            headers.insert(name, value.parse().unwrap());
        }
        (headers, body, nonce)
    }

    async fn call(&self, request: Request) -> Value {
        let (headers, body, nonce) = self.signed(&self.agent, &request);
        let response = handle(State(self.state.clone()), ConnectInfo("127.0.0.1:1234".parse().unwrap()),
            headers, Bytes::from(body)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let signature = response.headers()[RESPONSE_HEADER].to_str().unwrap().to_owned();
        let bytes = axum::body::to_bytes(response.into_body(), MAX_BODY_BYTES).await.unwrap();
        let token = duduclaw_core::current_agent_token(&self.state.home, &self.identity, &self.agent).unwrap();
        assert!(duduclaw_core::verify_internal_request_signature(self.key.as_bytes(), &self.agent,
            &token, RESPONSE_DOMAIN, &nonce, &bytes, &signature));
        assert!(!duduclaw_core::verify_internal_request_signature(self.key.as_bytes(), &self.agent,
            &token, crate::conversation_ledger::route::RESPONSE_DOMAIN, &nonce, &bytes, &signature));
        serde_json::from_slice(&bytes).unwrap()
    }
}

fn request(op: Operation, turn: &str) -> Request {
    Request { op, turn_id: turn.into(), arguments: matches!(op, Operation::Ask).then(|| AskArguments {
        question: "要採用哪一個做法？".into(), options: vec!["甲".into(), "乙".into()],
        default_option: 0, wait_mins: None,
    }) }
}

async fn channel_turn(agent: &str, turn: &str, chat: &str, sender: &str) -> crate::turn_context::TurnGuard {
    let session = format!("telegram:{chat}#agent:{agent}");
    crate::knowledge::turn_requesters::CURRENT_REQUESTER.scope(RequesterIdentity::ChannelUser {
        channel: "telegram".into(), chat: chat.into(), sender: sender.into(),
        user_id: Some("owner".into()), attested_private: false,
    }, duduclaw_memory::feedback::CURRENT_SESSION_ID.scope(Some(session.clone()), async {
        crate::turn_context::register(agent, turn, &session).unwrap()
    })).await
}

async fn durable_channel_turn(f: &Fixture, turn: &str) -> crate::turn_context::TurnGuard {
    let sessions = crate::session::SessionManager::new(&f.state.home.join("sessions.db")).unwrap();
    sessions.get_or_create_with_origin(&format!("telegram:42#agent:{}", f.agent), &f.agent,
        &crate::session_origin::SessionOrigin::of_kind(crate::session_origin::OriginKind::Channel))
        .await.unwrap();
    let decision = crate::approval::DecisionContext {
        channel: "telegram".into(), account_id: "fixture-bot".into(),
        conversation_id: "42".into(), principal_id: "42".into(),
    };
    decision.validate().unwrap();
    crate::approval::CURRENT_DECISION_CONTEXT.scope(Some(decision),
        channel_turn(&f.agent, turn, "42", "42")).await
}

fn execution(kind: &str) -> crate::execution_source::ExecutionSource {
    crate::execution_source::ExecutionSource {
        kind: kind.into(), id: "source-1".into(), revision_hash: "a".repeat(64),
        skill: (kind == "autopilot_rule").then(|| ("daily".into(), "b".repeat(64))),
        owner_user_id: "owner".into(), trial: false,
    }
}

#[tokio::test]
async fn production_route_persists_ask_before_success() {
    use tower::ServiceExt;
    let f = Fixture::new();
    let _turn = durable_channel_turn(&f, "durable-turn").await;
    let app = router(f.state.home.clone());
    let (headers, body, nonce) = f.signed(&f.agent, &request(Operation::Ask, "durable-turn"));
    let mut http_request = axum::http::Request::builder().method("POST").uri(ROUTE)
        .body(axum::body::Body::from(body)).unwrap();
    *http_request.headers_mut() = headers;
    http_request.extensions_mut().insert(ConnectInfo("127.0.0.1:1234".parse::<SocketAddr>().unwrap()));
    let response = app.oneshot(http_request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let signature = response.headers()[RESPONSE_HEADER].to_str().unwrap().to_owned();
    let bytes = axum::body::to_bytes(response.into_body(), MAX_BODY_BYTES).await.unwrap();
    let token = duduclaw_core::current_agent_token(&f.state.home, &f.identity, &f.agent).unwrap();
    assert!(duduclaw_core::verify_internal_request_signature(f.key.as_bytes(), &f.agent, &token,
        RESPONSE_DOMAIN, &nonce, &bytes, &signature));
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["ok"], true, "{value}");
    assert_eq!(value["paused"], true);
    let store = crate::owner_ask::store::Store::open(&f.state.home).unwrap();
    let ask = store.get(value["id"].as_str().unwrap()).unwrap().unwrap();
    assert_eq!(ask.agent_id, f.agent);
    assert_eq!(ask.turn_id, "durable-turn");
    assert_eq!(ask.owner_user_id.as_deref(), Some("owner"));
    assert_eq!(ask.state, crate::owner_ask::state::State::Waiting);
    assert_eq!(ask.timeout_action, crate::owner_ask::config::TimeoutAction::Default);
    assert!(crate::turn_context::owner_ask_turn(&f.agent, "durable-turn").unwrap().paused);
}

#[tokio::test]
async fn durable_backend_rechecks_config_and_missing_database() {
    let f = Fixture::new();
    let _turn = durable_channel_turn(&f, "durable-gates").await;
    let store = crate::owner_ask::store::Store::open(&f.state.home).unwrap();
    let backend = crate::owner_ask::backend::DurableBackend::new(f.state.home.clone(), store);
    let snapshot = crate::turn_context::owner_ask_turn(&f.agent, "durable-gates").unwrap();
    let context = resolve(&f.agent, "durable-gates", &snapshot).unwrap();
    assert!(backend.available(&context));
    std::fs::write(f.state.home.join("config.toml"), "[owner_ask]\nenabled=false\n").unwrap();
    assert!(!backend.available(&context));
    assert!(backend.ask(context.clone(), request(Operation::Ask, "durable-gates").arguments.unwrap()).await.is_err());
    std::fs::write(f.state.home.join("config.toml"), "").unwrap();
    assert!(backend.available(&context));
    let path = crate::fs_safe::sqlite::database_path(&f.state.home, crate::owner_ask::store::DATABASE);
    std::fs::rename(&path, path.with_extension("saved")).unwrap();
    assert!(!backend.available(&context));
    assert!(backend.ask(context, request(Operation::Ask, "durable-gates").arguments.unwrap()).await.is_err());
    assert!(!path.exists());
}

#[tokio::test]
async fn route_rejects_bad_signature() {
    let f = Fixture::new();
    let _turn = channel_turn(&f.agent, "turn", "42", "42").await;
    for missing in [false, true] {
        let (mut headers, body, _) = f.signed(&f.agent, &request(Operation::Ask, "turn"));
        if missing { headers.remove(auth::SIGNATURE_HEADER); }
        else { headers.insert(auth::SIGNATURE_HEADER, "0".repeat(64).parse().unwrap()); }
        let response = handle(State(f.state.clone()), ConnectInfo("127.0.0.1:1234".parse().unwrap()),
            headers, Bytes::from(body)).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
    assert_eq!(f.backend.asks.load(Ordering::SeqCst), 0);
    assert_eq!(f.call(request(Operation::Paused, "turn")).await["paused"], false);
}

#[tokio::test]
async fn route_rejects_unknown_turn() {
    let f = Fixture::new();
    for turn in ["unknown", "", "bad\nturn"] {
        for op in [Operation::Eligible, Operation::Ask, Operation::Paused] {
            let value = f.call(request(op, turn)).await;
            assert_eq!(value["ok"], false);
            assert_eq!(value["paused"], true);
        }
    }
    let guard = channel_turn(&f.agent, "ended", "42", "42").await;
    drop(guard);
    assert_eq!(f.call(request(Operation::Ask, "ended")).await["ok"], false);
    assert_eq!(f.backend.asks.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn route_rejects_other_agent_turn() {
    let f = Fixture::new();
    let _other = channel_turn("other-employee", "other-turn", "42", "42").await;
    assert_eq!(f.call(request(Operation::Ask, "other-turn")).await["ok"], false);
    assert_eq!(f.backend.asks.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn route_classifies_chat_goal_schedule() {
    let f = Fixture::new();
    let _chat = channel_turn(&f.agent, "chat", "42", "42").await;
    let value = f.call(request(Operation::Eligible, "chat")).await;
    assert_eq!(value["eligible"], true);
    assert_eq!(value["kind"], "chat");

    let session = format!("webchat:webchat:{}:conversation#agent:{}",
        crate::webchat::webchat_owner_tag("owner"), f.agent);
    let web = crate::ccr_runtime::AUTHENTICATED_WEBCHAT_PRINCIPAL.scope("owner".into(),
        crate::knowledge::turn_requesters::CURRENT_REQUESTER.scope(RequesterIdentity::DashboardUser {
            user_id: "owner".into(),
        }, duduclaw_memory::feedback::CURRENT_SESSION_ID.scope(Some(session.clone()), async {
            crate::turn_context::register(&f.agent, "web", &session).unwrap()
        }))).await;
    assert_eq!(f.call(request(Operation::Eligible, "web")).await["eligible"], true);
    drop(web);

    let mut task = crate::task_store::TaskRow::new("goal-1".into(), "goal".into(), String::new(),
        "normal".into(), f.agent.clone(), "owner".into());
    task.goal_mode = true;
    task.status = "in_progress".into();
    task.on_behalf_of = Some("user:owner".into());
    let _goal = crate::owner_ask::scope_goal(&task, async {
        crate::turn_context::register(&f.agent, "goal", "runtime:goal").unwrap()
    }).await;
    let value = f.call(request(Operation::Eligible, "goal")).await;
    assert_eq!(value["eligible"], true);
    assert_eq!(value["kind"], "goal");

    for kind in ["cron", "assign_schedule"] {
        let _schedule = crate::execution_source::scope(&f.agent, Some(execution(kind)), async {
            crate::turn_context::register(&f.agent, kind, "runtime:schedule").unwrap()
        }).await;
        let value = f.call(request(Operation::Eligible, kind)).await;
        assert_eq!(value["eligible"], true);
        assert_eq!(value["kind"], "schedule");
        let snapshot = crate::turn_context::owner_ask_turn(&f.agent, kind).unwrap();
        let context = resolve(&f.agent, kind, &snapshot).unwrap();
        assert_eq!(context.owner_user_id.as_deref(), Some("owner"));
        assert_eq!(context.ref_id, "source-1");
    }
}

#[tokio::test]
async fn route_rejects_group_and_autopilot() {
    let f = Fixture::new();
    let _group = channel_turn(&f.agent, "group", "-10042", "42").await;
    let _autopilot = crate::execution_source::scope(&f.agent, Some(execution("autopilot_rule")), async {
        channel_turn(&f.agent, "autopilot", "42", "42").await
    }).await;
    // A system sender (or accounting marker) alone is never execution authority.
    let _system = crate::knowledge::turn_requesters::CURRENT_REQUESTER.scope(RequesterIdentity::System {
        kind: "cron".into(), on_behalf_of: Some("owner".into()),
    }, crate::claude_runner::REPLY_SENDER.scope("cron".into(), async {
        crate::turn_context::register(&f.agent, "system", "runtime:cron").unwrap()
    })).await;
    for turn in ["group", "autopilot", "system"] {
        assert_eq!(f.call(request(Operation::Eligible, turn)).await["eligible"], false);
        assert_eq!(f.call(request(Operation::Ask, turn)).await["ok"], false);
    }
    assert_eq!(f.backend.asks.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn route_one_ask_per_turn() {
    let f = Fixture::new();
    let first = channel_turn(&f.agent, "turn", "42", "42").await;
    let overlap = channel_turn(&f.agent, "turn", "42", "42").await;
    assert_eq!(f.call(request(Operation::Paused, "turn")).await["paused"], false);
    let (a, b) = tokio::join!(f.call(request(Operation::Ask, "turn")), f.call(request(Operation::Ask, "turn")));
    assert_eq!(usize::from(a["ok"] == true) + usize::from(b["ok"] == true), 1);
    assert_eq!(f.call(request(Operation::Paused, "turn")).await["paused"], true);
    assert_eq!(f.call(request(Operation::Eligible, "turn")).await["eligible"], false);
    drop(overlap);
    assert_eq!(f.call(request(Operation::Ask, "turn")).await["ok"], false);
    assert_eq!(f.backend.asks.load(Ordering::SeqCst), 1);
    drop(first);
    assert_eq!(f.call(request(Operation::Paused, "turn")).await["ok"], false);
}

#[tokio::test]
async fn route_rejects_replay_remote_peer_and_system_identity() {
    let f = Fixture::new();
    let _turn = channel_turn(&f.agent, "turn", "42", "42").await;
    let (headers, body, _) = f.signed(&f.agent, &request(Operation::Eligible, "turn"));
    for (peer, expected) in [("192.0.2.1:1234", StatusCode::UNAUTHORIZED),
        ("127.0.0.1:1234", StatusCode::OK), ("127.0.0.1:1234", StatusCode::UNAUTHORIZED)] {
        let response = handle(State(f.state.clone()), ConnectInfo(peer.parse().unwrap()),
            headers.clone(), Bytes::from(body.clone())).await;
        assert_eq!(response.status(), expected);
    }
    for agent in ["cron", "autopilot", "workflow", "CRON"] {
        let dir = f.state.home.join("agents").join(agent);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent.toml"), "[capabilities]\n").unwrap();
        let (headers, body, _) = f.signed(agent, &request(Operation::Ask, "turn"));
        assert_eq!(handle(State(f.state.clone()), ConnectInfo("127.0.0.1:1234".parse().unwrap()),
            headers, Bytes::from(body)).await.status(), StatusCode::UNAUTHORIZED);
    }
    assert_eq!(f.backend.asks.load(Ordering::SeqCst), 0);
}

#[test]
fn route_rejects_caller_identity_and_approval_fields() {
    for key in ["agent_id", "sender", "owner_user_id", "session_id", "kind", "ref_id", "approval_id"] {
        let mut value = serde_json::to_value(request(Operation::Ask, "turn")).unwrap();
        value[key] = json!("forged");
        assert!(serde_json::from_value::<Request>(value).is_err(), "{key}");
        let mut value = serde_json::to_value(request(Operation::Ask, "turn")).unwrap();
        value["arguments"][key] = json!("forged");
        assert!(serde_json::from_value::<Request>(value).is_err(), "{key}");
    }
}

#[tokio::test]
async fn route_missing_backend_and_uncertain_write_fail_closed() {
    let mut f = Fixture::new();
    let _turn = channel_turn(&f.agent, "turn", "42", "42").await;
    Arc::get_mut(&mut f.state).unwrap().backend = None;
    assert_eq!(f.call(request(Operation::Eligible, "turn")).await["eligible"], false);
    assert_eq!(f.call(request(Operation::Ask, "turn")).await["ok"], false);
    assert_eq!(f.call(request(Operation::Paused, "turn")).await["paused"], false);
    let backend = Arc::new(TestBackend { asks: AtomicUsize::new(0), fail: true });
    Arc::get_mut(&mut f.state).unwrap().backend = Some(backend.clone());
    assert_eq!(f.call(request(Operation::Ask, "turn")).await["ok"], false);
    assert_eq!(f.call(request(Operation::Paused, "turn")).await["paused"], true);
    assert_eq!(f.call(request(Operation::Ask, "turn")).await["ok"], false);
    assert_eq!(backend.asks.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn route_stale_snapshot_cannot_claim_replacement_registration() {
    let f = Fixture::new();
    let _first = channel_turn(&f.agent, "turn", "42", "42").await;
    let snapshot = crate::turn_context::owner_ask_turn(&f.agent, "turn").unwrap();
    let _replacement = channel_turn(&f.agent, "turn", "43", "43").await;
    assert!(!crate::turn_context::claim_owner_ask(&f.agent, "turn", &snapshot));
    assert_eq!(f.call(request(Operation::Paused, "turn")).await["paused"], false);
}

#[tokio::test]
async fn route_chat_requires_exact_verified_private_identity() {
    let f = Fixture::new();
    for (channel, chat, sender, user, attested, session, allowed) in [
        ("telegram", "42", "42", None, false, "telegram:42", false),
        ("telegram", "42", "42", Some("owner"), false, "telegram:43", false),
        ("slack", "group:C42", "U42", Some("owner"), false, "slack:group:C42", false),
        ("line", "C42", "U42", Some("owner"), false, "line:C42", false),
        ("googlechat", "spaces/A", "users/42", Some("owner"), false, "googlechat:spaces/A", false),
        ("googlechat", "spaces/A", "users/42", Some("owner"), true, "googlechat:spaces/A", true),
        ("googlechat", "spaces/A", "users/42", Some("owner"), true, "googlechat:spaces/B", false),
        ("widget", "visitor", "visitor", Some("owner"), true, "widget:visitor", false),
    ] {
        let turn = uuid::Uuid::new_v4().simple().to_string();
        let _guard = crate::knowledge::turn_requesters::CURRENT_REQUESTER.scope(RequesterIdentity::ChannelUser {
            channel: channel.into(), chat: chat.into(), sender: sender.into(),
            user_id: user.map(str::to_owned), attested_private: attested,
        }, duduclaw_memory::feedback::CURRENT_SESSION_ID.scope(Some(session.into()), async {
            crate::turn_context::register(&f.agent, &turn, session).unwrap()
        })).await;
        assert_eq!(f.call(request(Operation::Eligible, &turn)).await["eligible"], allowed, "{session}");
    }
    let session = format!("webchat:webchat:{}:conversation", crate::webchat::webchat_owner_tag("other-owner"));
    let _guard = crate::ccr_runtime::AUTHENTICATED_WEBCHAT_PRINCIPAL.scope("owner".into(),
        crate::knowledge::turn_requesters::CURRENT_REQUESTER.scope(RequesterIdentity::DashboardUser {
            user_id: "owner".into(),
        }, duduclaw_memory::feedback::CURRENT_SESSION_ID.scope(Some(session.clone()), async {
            crate::turn_context::register(&f.agent, "wrong-web-owner", &session).unwrap()
        }))).await;
    assert_eq!(f.call(request(Operation::Eligible, "wrong-web-owner")).await["eligible"], false);
}

#[tokio::test]
async fn route_goal_scope_never_comes_from_accounting_or_another_employee() {
    let f = Fixture::new();
    let _accounting = crate::runtime::GOAL_ROUND_ATTRIBUTION.scope(crate::runtime::GoalRoundAttribution {
        episode_id: "goal-1".into(), round: Some(1),
    }, async { crate::turn_context::register(&f.agent, "accounting", "runtime:goal").unwrap() }).await;
    assert_eq!(f.call(request(Operation::Eligible, "accounting")).await["eligible"], false);
    let mut task = crate::task_store::TaskRow::new("goal-1".into(), "goal".into(), String::new(),
        "normal".into(), "other-employee".into(), "owner".into());
    task.goal_mode = true;
    task.status = "in_progress".into();
    let _other = crate::owner_ask::scope_goal(&task, async {
        crate::turn_context::register(&f.agent, "other-goal", "runtime:goal").unwrap()
    }).await;
    assert_eq!(f.call(request(Operation::Eligible, "other-goal")).await["eligible"], false);
    task.assigned_to = f.agent.clone();
    task.goal_mode = false;
    let _plain = crate::owner_ask::scope_goal(&task, async {
        crate::turn_context::register(&f.agent, "plain-task", "runtime:task").unwrap()
    }).await;
    assert_eq!(f.call(request(Operation::Eligible, "plain-task")).await["eligible"], false);
}

#[tokio::test]
async fn route_body_limit_is_mounted() {
    use axum::{body::Body, http::Request as HttpRequest};
    use tower::ServiceExt;
    let f = Fixture::new();
    let mut request = HttpRequest::builder().method("POST").uri(ROUTE)
        .body(Body::from(vec![b'x'; MAX_BODY_BYTES + 1])).unwrap();
    request.extensions_mut().insert(ConnectInfo("127.0.0.1:1234".parse::<SocketAddr>().unwrap()));
    let response = router(f.state.home.clone()).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn route_rate_limit_and_unreadable_employee_fail_closed() {
    let f = Fixture::new();
    let _turn = channel_turn(&f.agent, "turn", "42", "42").await;
    let now = Instant::now();
    for _ in 0..auth::RATE_LIMIT_PER_MINUTE { assert!(f.state.rate.allow(&f.agent, now)); }
    let (headers, body, _) = f.signed(&f.agent, &request(Operation::Ask, "turn"));
    assert_eq!(handle(State(f.state.clone()), ConnectInfo("127.0.0.1:1234".parse().unwrap()),
        headers, Bytes::from(body)).await.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(f.backend.asks.load(Ordering::SeqCst), 0);

    let f = Fixture::new();
    for raw in [b"[invalid".as_slice(), &[0xff]] {
        std::fs::write(f.state.home.join("agents").join(&f.agent).join("agent.toml"), raw).unwrap();
        let (headers, body, _) = f.signed(&f.agent, &request(Operation::Ask, "turn"));
        assert_eq!(handle(State(f.state.clone()), ConnectInfo("127.0.0.1:1234".parse().unwrap()),
            headers, Bytes::from(body)).await.status(), StatusCode::UNAUTHORIZED);
    }
    assert_eq!(f.backend.asks.load(Ordering::SeqCst), 0);
}
