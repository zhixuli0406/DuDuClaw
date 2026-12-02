use super::*;
use crate::conversation_ledger::delivery::tests::{seed, notices};
use crate::test_channel_provider::TestChannelProvider;

async fn fixture() -> (tempfile::TempDir, RouteState, TestChannelProvider) {
    let home = tempfile::tempdir().unwrap();
    let provider = TestChannelProvider::start().await;
    let dir = home.path().join("agents/bot");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("agent.toml"), "[capabilities]\nallowed_tools=['mcp__duduclaw__*']\nrecipients=['telegram:42']\n").unwrap();
    std::fs::write(home.path().join("config.toml"), format!(
        "[channels]\ntelegram_bot_token={:?}\n[security]\nrecipient_guard='ask'\negress_guard='off'\n", provider.token)).unwrap();
    seed(home.path(), "bot", "telegram:42").await;
    let state = RouteState { home: home.path().into(),
        registry: Arc::new(RwLock::new(AgentRegistry::new(home.path().join("agents")))),
        replay: ReplayGuard::default(), rate: RateLimiter::default(), http: reqwest::Client::new() };
    (home, state, provider)
}

fn request() -> Request {
    Request { op: "send_message".into(), arguments: json!({"channel":"telegram","chat_id":"42","text":"通知🙂"}),
        turn_id: None, approval_id: None }
}

#[test]
fn request_rejects_caller_identity_session_and_delivery_assertions() {
    for key in ["sending_agent", "agent_id", "sender_agent", "session_id", "notice_kind", "delivered", "reply_channel"] {
        let mut body = serde_json::to_value(request()).unwrap();
        body[key] = json!("forged");
        assert!(serde_json::from_value::<Request>(body).is_err(), "{key}");
    }
}

#[test]
fn route_future_sizes() {
    let home = tempfile::tempdir().unwrap();
    let state = Arc::new(RouteState { home: home.path().into(),
        registry: Arc::new(RwLock::new(AgentRegistry::new(home.path().join("agents")))),
        replay: ReplayGuard::default(), rate: RateLimiter::default(), http: reqwest::Client::new() });
    let req = request();
    let message: Message = serde_json::from_value(req.arguments.clone()).unwrap();
    // Measure the unboxed entry points, without polling or sending anything.
    let sizes = [
        ("route.handle", std::mem::size_of_val(&handle(State(state.clone()),
            ConnectInfo("127.0.0.1:1234".parse().unwrap()), HeaderMap::new(), Bytes::new()))),
        ("route.execute", std::mem::size_of_val(&execute(&state, "bot", &req))),
        ("route.admit", std::mem::size_of_val(&admit(&state, "bot", &req, &message))),
    ];
    for (name, size) in sizes {
        eprintln!("{name}: {size} bytes");
        assert!(size <= 8 * 1024, "{name}: {size} > 8192; box large sub-futures at call sites");
    }
}

#[tokio::test]
async fn authenticates_employee_body_peer_and_replay_before_delivery() {
    let (home, state, provider) = fixture().await;
    let identity = duduclaw_core::ensure_identity_key(home.path()).unwrap();
    let key = crate::mcp_internal_key::ensure_internal_mcp_key_for_gateway(home.path(), "127.0.0.1:18789".parse().unwrap(), true, None).unwrap();
    let token = duduclaw_core::mint_identity_token(&identity, "bot");
    let body = serde_json::to_vec(&request()).unwrap();
    let timestamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs().to_string();
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let signature = duduclaw_core::internal_request_signature(key.as_bytes(), "bot", &token, &timestamp, &nonce, &body);
    let mut headers = HeaderMap::new();
    for (name, value) in [(auth::AGENT_ID_HEADER, "bot"), (auth::TIMESTAMP_HEADER, timestamp.as_str()),
        (auth::NONCE_HEADER, nonce.as_str()), (auth::SIGNATURE_HEADER, signature.as_str())] {
        headers.insert(name, value.parse().unwrap());
    }
    let state = Arc::new(state);
    let peer = "127.0.0.1:1234".parse().unwrap();
    let call = |headers, peer, body: Vec<u8>| handle(State(state.clone()), ConnectInfo(peer), headers, Bytes::from(body));
    assert_eq!(call(headers.clone(), "192.0.2.1:1234".parse().unwrap(), body.clone()).await.status(), StatusCode::UNAUTHORIZED);
    let mut forged = headers.clone();
    forged.insert(auth::AGENT_ID_HEADER, "other".parse().unwrap());
    assert_eq!(call(forged, peer, body.clone()).await.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(call(headers.clone(), peer, b"{}".to_vec()).await.status(), StatusCode::UNAUTHORIZED);
    assert!(provider.requests().is_empty());
    let response = call(headers.clone(), peer, body.clone()).await;
    assert_eq!(response.status(), StatusCode::OK);
    let response_signature = response.headers()[RESPONSE_HEADER].to_str().unwrap().to_owned();
    let bytes = axum::body::to_bytes(response.into_body(), 8192).await.unwrap();
    assert!(duduclaw_core::verify_internal_request_signature(key.as_bytes(), "bot", &token,
        RESPONSE_DOMAIN, &nonce, &bytes, &response_signature));
    assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap()["ok"], true);
    assert_eq!(call(headers, peer, body).await.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(provider.requests().len(), 1);
    assert_eq!(notices(home.path()).len(), 1);
}

#[tokio::test]
async fn success_records_once_failure_denied_and_current_chat_do_not() {
    for mode in ["success", "failure", "denied", "current", "disabled", "cleared"] {
        let (home, state, provider) = fixture().await;
        let mut req = request();
        let turn = uuid::Uuid::new_v4().to_string();
        let _guard = crate::turn_context::register("bot", &turn, "telegram:42").unwrap();
        if mode == "current" { req.turn_id = Some(turn); }
        if mode == "failure" { provider.enqueue_response("sendMessage", json!({"__status":403,"ok":false})); }
        if mode == "denied" { req.arguments["chat_id"] = json!("43"); }
        if mode == "disabled" {
            let config = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
            std::fs::write(home.path().join("config.toml"), config.replace("[channels]", "[channels]\nrecord_outbound_notices=false")).unwrap();
        }
        if mode == "cleared" {
            rusqlite::Connection::open(home.path().join("sessions.db")).unwrap()
                .execute("UPDATE sessions SET archived_at='2000-01-01', archive_reason='user' WHERE id='telegram:42'", []).unwrap();
        }
        let result = execute(&state, "bot", &req).await;
        assert_eq!(result.is_ok(), !matches!(mode, "failure" | "denied"), "{mode}");
        let rows = notices(home.path());
        assert_eq!(rows.len(), usize::from(mode == "success"), "{mode}");
        if mode == "success" { assert_eq!(rows[0].1, "agent_message"); assert!(rows[0].2.contains("通知🙂")); }
        if mode == "denied" { assert!(provider.requests().is_empty()); }
    }
}

#[test]
fn current_conversation_uses_exact_agent_chat_and_thread() {
    let turn = uuid::Uuid::new_v4().to_string();
    let _guard = crate::turn_context::register("bot", &turn, "telegram:42#agent:bot").unwrap();
    assert!(current_conversation("bot", Some(&turn), "telegram", "42"));
    assert!(!current_conversation("other", Some(&turn), "telegram", "42"));
    assert!(!current_conversation("bot", Some(&turn), "telegram", "420"));
    let thread = uuid::Uuid::new_v4().to_string();
    let _thread = crate::turn_context::register("bot", &thread, "telegram:42:7").unwrap();
    assert!(!current_conversation("bot", Some(&thread), "telegram", "42"));
}

#[tokio::test]
async fn approved_recipient_is_payload_bound_and_consumed_once() {
    use crate::approval::{ApprovalBroker, ApprovalStatus, action_grant::{ActionGrant, ACTION_GRANT_KEY, CONSUMED_PREFIX}};
    let (_home, state, provider) = fixture().await;
    let mut req = request();
    req.arguments["chat_id"] = json!("43");
    let mut payload = json!({"name":"send_message","arguments":req.arguments,
        "egress_guard":{"sources":[],"recipient_guard":"outside_allowed_recipients"}});
    let grant = ActionGrant::build("bot", "send_message", &payload);
    payload[ACTION_GRANT_KEY] = grant.to_json();
    let broker = ApprovalBroker::open(&state.home).unwrap();
    let id = broker.request("bot", "mcp_call", "send", payload, 300).await.unwrap();
    assert!(broker.decide(&id, true, "dashboard:test").await.is_err());
    broker.decide_egress_dashboard(&id, &duduclaw_auth::UserContext::admin_fallback(), true).await.unwrap();
    req.approval_id = Some(id.as_str().into());
    req.arguments["text"] = json!("changed");
    assert!(execute(&state, "bot", &req).await.is_err());
    assert!(provider.requests().is_empty());
    assert_eq!(broker.get(&id).await.unwrap().unwrap().status, ApprovalStatus::Approved);
    req.arguments["text"] = json!("通知🙂");
    req.arguments["chat_id"] = json!("44");
    assert!(execute(&state, "bot", &req).await.is_err());
    assert!(provider.requests().is_empty());
    assert_eq!(broker.get(&id).await.unwrap().unwrap().status, ApprovalStatus::Approved);
    req.arguments["chat_id"] = json!("43");
    assert!(execute(&state, "bot", &req).await.is_ok());
    let consumed = broker.get(&id).await.unwrap().unwrap();
    assert_eq!(consumed.status, ApprovalStatus::Invalidated);
    assert!(consumed.invalidated_reason.as_deref().unwrap().starts_with(CONSUMED_PREFIX));
    assert!(execute(&state, "bot", &req).await.is_err());
    assert_eq!(provider.requests().len(), 1);
}

#[tokio::test]
async fn takeover_denies_send_and_partial_delivery_records_only_accepted_chunks() {
    let (home, state, provider) = fixture().await;
    duduclaw_core::takeover_state::begin(home.path(), &duduclaw_core::takeover_state::BeginRequest {
        conversation: "telegram:42".into(), agent_id: "bot".into(), holder_user_id: "99".into(), holder_display: "Manager".into(),
    }, &duduclaw_core::takeover_state::TakeoverConfig::default(), chrono::Utc::now()).unwrap();
    assert!(execute(&state, "bot", &request()).await.is_err());
    assert!(provider.requests().is_empty());
    assert!(notices(home.path()).is_empty());

    let (home, state, provider) = fixture().await;
    provider.enqueue_response("sendMessage", json!({"ok":true,"result":{}}));
    provider.enqueue_response("sendMessage", json!({"__status":403,"ok":false}));
    let mut req = request();
    req.arguments["text"] = json!("a".repeat(6000));
    assert!(execute(&state, "bot", &req).await.is_err());
    let rows = notices(home.path());
    assert_eq!(rows.len(), 1);
    assert_eq!(crate::session_notice::strip_envelope(&rows[0].2), provider.requests()[0].body["text"].as_str().unwrap());
}

#[tokio::test]
async fn unreadable_policy_denied_tool_and_missing_employee_fail_closed() {
    for mode in ["config", "agent", "invalid_capabilities", "denied_tool"] {
        let (home, state, provider) = fixture().await;
        match mode {
            "config" => std::fs::write(home.path().join("config.toml"), "[invalid").unwrap(),
            "agent" => std::fs::remove_file(home.path().join("agents/bot/agent.toml")).unwrap(),
            "invalid_capabilities" => std::fs::write(home.path().join("agents/bot/agent.toml"), "[capabilities]\nallowed_tools=17\n").unwrap(),
            _ => std::fs::write(home.path().join("agents/bot/agent.toml"), "[capabilities]\ndenied_tools=['send_message']\n").unwrap(),
        }
        assert!(execute(&state, "bot", &request()).await.is_err(), "{mode}");
        assert!(provider.requests().is_empty());
        assert!(notices(home.path()).is_empty());
    }
}
