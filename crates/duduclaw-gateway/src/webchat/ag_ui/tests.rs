use super::*;
use axum::{body::{Body, to_bytes}, http::Request};
use duduclaw_auth::{AccessLevel, UserRole};
use tower::ServiceExt;

struct Fixture { home: tempfile::TempDir, chat: Arc<WebChatState>, token: String, user: String }
impl Fixture {
    async fn new(role: UserRole) -> Self {
        let home = tempfile::tempdir().unwrap();
        crate::trigger_route::tests::write_agent(&home.path().join("agents"), "worker", "Worker", "@worker", "specialist", "");
        std::fs::write(home.path().join("config.toml"), "").unwrap();
        let ctx = crate::agent_channels::e2e_tests::reply_ctx(home.path()).await;
        let db = Arc::new(UserDb::new(&home.path().join("users.db")).unwrap());
        let user = db.create_user("agui@example.test", "User", "AGUI-test-password-123", role).unwrap();
        let jwt = Arc::new(JwtConfig::new(b"ag-ui-fixture-key-long-enough-for-jwt"));
        let token = crate::auth_config::issue_test_access_token(&db, &jwt, &user, &[]);
        crate::mfa::reload_policy(home.path());
        let chat = Arc::new(WebChatState::new(ctx, jwt, db));
        Self { home, chat, token, user: user.id }
    }
    fn input(&self) -> RunInput {
        serde_json::from_value(json!({"threadId":"thread", "runId":"run", "messages":[{"id":"u", "role":"user", "content":"hello"}]})).unwrap()
    }
    fn request(&self, token: Option<&str>, input: Value) -> Request<Body> {
        let mut builder = Request::builder().method("POST").uri("/api/ag-ui/agents/worker/runs").header("content-type", "application/json");
        if let Some(token) = token { builder = builder.header("authorization", format!("Bearer {token}")); }
        builder.body(Body::from(input.to_string())).unwrap()
    }
    fn state(&self) -> Arc<AgUiState> {
        Arc::new(AgUiState { chat: self.chat.clone(), journal: Some(store::Store::open(self.home.path()).unwrap()),
            admission: tokio::sync::Mutex::new(()), connections: Mutex::new(HashMap::new()),
            runs: Mutex::new(HashMap::new()), receipts: Mutex::new(HashMap::new()) })
    }
    fn connection(&self, input: RunInput) -> (Connection, mpsc::Receiver<Frame>) {
        let (output, rx) = mpsc::channel(8);
        (Connection { input, claims: self.chat.jwt_config.verify_access_token(&self.token).unwrap().into(), output }, rx)
    }
}
async fn frame(rx: &mut mpsc::Receiver<Frame>) -> Value {
    let frame = tokio::time::timeout(Duration::from_secs(30), rx.recv()).await.unwrap().unwrap();
    frame.event().expect("SSE frame must pass its final delivery fence");
    let _ = frame.ack.send(());
    frame.value
}
async fn events(response: Response) -> Vec<Value> {
    let bytes = tokio::time::timeout(Duration::from_secs(30), to_bytes(response.into_body(), MAX_BODY * 4)).await.unwrap().unwrap();
    std::str::from_utf8(&bytes).unwrap().lines().filter_map(|line| line.strip_prefix("data: ").or_else(|| line.strip_prefix("data:")))
        .map(|data| serde_json::from_str(data).unwrap()).collect()
}

#[tokio::test]
async fn auth_refused_without_valid_bearer_or_for_suspended_user() {
    let f = Fixture::new(UserRole::Admin).await;
    let app = router(f.chat.clone());
    for token in [None, Some("invalid"), Some("widget:fake")] {
        assert_eq!(app.clone().oneshot(f.request(token, json!({}))).await.unwrap().status(), StatusCode::UNAUTHORIZED);
    }
    f.chat.user_db.set_user_status(&f.user, duduclaw_auth::UserStatus::Suspended).unwrap();
    assert_eq!(app.oneshot(f.request(Some(&f.token), serde_json::to_value(f.input()).unwrap())).await.unwrap().status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn unbound_employee_refused_before_stream() {
    let f = Fixture::new(UserRole::Employee).await;
    let response = router(f.chat.clone()).oneshot(f.request(Some(&f.token), serde_json::to_value(f.input()).unwrap())).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn viewer_cannot_start_an_ag_ui_run() {
    let f = Fixture::new(UserRole::Employee).await;
    f.chat.user_db.bind_agent(&f.user, "worker", AccessLevel::Viewer).unwrap();
    let response = router(f.chat.clone()).oneshot(f.request(Some(&f.token), serde_json::to_value(f.input()).unwrap())).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn queued_sse_frame_rechecks_acl_generation_and_edition_at_emission() {
    for change in ["unchanged", "unbind", "generation", "edition", "edition_roundtrip"] {
        let f = Fixture::new(if change.starts_with("edition") { UserRole::Manager } else { UserRole::Employee }).await;
        crate::team_edition::record(f.home.path(), duduclaw_core::EditionProfile::Enterprise);
        if change.starts_with("edition") {
            let report = f.chat.user_db.create_user("report@example.test", "Report", "AGUI-report-password-123", UserRole::Employee).unwrap();
            f.chat.user_db.bind_agent(&report.id, "worker", AccessLevel::Owner).unwrap();
            f.chat.user_db.set_manager(&report.id, Some(&f.user)).unwrap();
            assert!(f.chat.user_db.effective_access(&f.user).unwrap().unwrap().direct.is_empty());
        } else {
            f.chat.user_db.bind_agent(&f.user, "worker", AccessLevel::Operator).unwrap();
        }
        let state = f.state();
        let (connection, _rx) = f.connection(f.input());
        let source = crate::channel_reply::ReplyDeliveryFence::test_live();
        let permit = delivery::Permit::capture(&state, &f.user, "worker", &connection, source.clone()).await.unwrap();
        let (ack, _received) = oneshot::channel();
        let frame = Frame { value: json!({"type":"TEXT_MESSAGE_CONTENT", "delta":"protected"}), ack, permit: Some(permit) };
        match change {
            "unbind" => f.chat.user_db.unbind_agent(&f.user, "worker").unwrap(),
            "generation" => f.chat.user_db.bind_agent(&f.user, "unrelated", AccessLevel::Owner).unwrap(),
            "edition" | "edition_roundtrip" => {
                crate::team_edition::record(f.home.path(), duduclaw_core::EditionProfile::Personal);
                if change == "edition_roundtrip" { crate::team_edition::record(f.home.path(), duduclaw_core::EditionProfile::Enterprise); }
            }
            _ => (),
        }
        assert_eq!(frame.event().is_ok(), change == "unchanged", "{change}");
        assert_eq!(source.latched_valid(), change == "unchanged", "{change}");
    }
}

#[tokio::test]
async fn acl_loss_after_staging_refuses_sse_content_and_retracts_history() {
    let f = Fixture::new(UserRole::Employee).await;
    f.chat.user_db.bind_agent(&f.user, "worker", AccessLevel::Operator).unwrap();
    let state = f.state();
    let broker = state.chat.approvals.clone().unwrap();
    let sid = session_id(&f.user, "worker", "thread");
    let mut seam = crate::agent_channels::e2e_seam::arm_waiting(f.home.path());
    let (connection, mut rx) = f.connection(f.input());
    let (_incoming_tx, incoming) = mpsc::channel(1);
    let lease = RunLease { state: state.clone(), sid: sid.clone() };
    let worker = tokio::spawn(run::start(state, broker, lease, f.user.clone(), "worker".into(), sid.clone(),
        "host-turn".into(), format!("user:{}", f.user), "hello".into(), connection, incoming, Arc::new(AtomicBool::new(false)), Duration::from_secs(1830)));
    assert_eq!(frame(&mut rx).await["type"], "RUN_STARTED");
    let turn = tokio::time::timeout(Duration::from_secs(30), seam.entered.recv()).await.unwrap().unwrap();
    turn.release.send(()).unwrap();
    assert_eq!(frame(&mut rx).await["type"], "TEXT_MESSAGE_START");
    let pending = tokio::time::timeout(Duration::from_secs(30), rx.recv()).await.unwrap().unwrap();
    assert_eq!(pending.value["type"], "TEXT_MESSAGE_CONTENT");
    assert!(f.chat.ctx.session_manager.webchat_history(&sid).await.unwrap().iter().all(|row| row.message.role != "assistant"));
    f.chat.user_db.unbind_agent(&f.user, "worker").unwrap();
    assert!(pending.event().is_err(), "revocation after enqueue must suppress the buffered content");
    drop(pending);
    drop(rx);
    tokio::time::timeout(Duration::from_secs(30), worker).await.unwrap().unwrap();
    assert!(f.chat.ctx.session_manager.webchat_history(&sid).await.unwrap().iter().all(|row| row.message.role != "assistant"));
}

#[tokio::test]
async fn final_delivery_checks_actual_answering_employee() {
    let f = Fixture::new(UserRole::Employee).await;
    f.chat.user_db.bind_agent(&f.user, "worker", AccessLevel::Operator).unwrap();
    crate::trigger_route::tests::write_agent(&f.home.path().join("agents"), "other", "Other", "@other", "specialist", "");
    f.chat.ctx.registry.write().await.scan().await.unwrap();
    let state = f.state();
    let sid = session_id(&f.user, "worker", "thread");
    let mut seam = crate::agent_channels::e2e_seam::arm_waiting(f.home.path());
    let release = tokio::spawn(async move {
        let turn = tokio::time::timeout(Duration::from_secs(30), seam.entered.recv()).await.unwrap().unwrap();
        turn.release.send(()).unwrap();
    });
    let (connection, mut rx) = f.connection(f.input());
    let receiver = tokio::spawn(async move {
        let mut count = 0;
        while let Some(frame) = rx.recv().await {
            frame.event().unwrap();
            count += 1;
            let _ = frame.ack.send(());
        }
        count
    });
    let (result, cleanup) = crate::channel_reply::with_delivery_cleanup(async {
        let mut guarded = crate::channel_reply::build_guarded_reply_for_agent(
            "hello", &f.chat.ctx, "worker", &sid, &f.user, None,
        ).await;
        // Admission was to worker; a trigger resolved the actual answer to
        // another loaded employee for which this account has no grant.
        guarded.answered_by = Some(crate::trigger_route::AnsweredBy {
            id: "other".into(), display_name: "Other".into(), via_trigger: true, session_id: sid.clone(),
        });
        delivery::reply(&state, &f.user, "worker", &sid, "host-turn", &connection, &guarded).await
    }).await;
    cleanup.unwrap();
    release.await.unwrap();
    drop(connection);
    assert!(result.is_err());
    assert_eq!(receiver.await.unwrap(), 0);
    assert!(f.chat.ctx.session_manager.webchat_history(&sid).await.unwrap().iter().all(|row| row.message.role != "assistant"));
}

#[tokio::test]
async fn normal_run_event_order_uses_guarded_pipeline() {
    let f = Fixture::new(UserRole::Employee).await;
    f.chat.user_db.bind_agent(&f.user, "worker", AccessLevel::Operator).unwrap();
    let _seam = crate::agent_channels::e2e_seam::arm_waiting(f.home.path());
    // arm_waiting permits explicit control without ever invoking a provider.
    let mut seam = _seam;
    let app = router(f.chat.clone());
    let response = app.clone().oneshot(f.request(Some(&f.token), serde_json::to_value(f.input()).unwrap())).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    let collect = tokio::spawn(events(response));
    let turn = tokio::time::timeout(Duration::from_secs(30), seam.entered.recv()).await.unwrap().unwrap();
    assert_eq!(turn.session_id, session_id(&f.user, "worker", "thread"));
    turn.release.send(()).unwrap();
    let output = collect.await.unwrap();
    assert_eq!(output.iter().map(|e| e["type"].as_str().unwrap()).collect::<Vec<_>>(),
        ["RUN_STARTED", "TEXT_MESSAGE_START", "TEXT_MESSAGE_CONTENT", "TEXT_MESSAGE_END", "RUN_FINISHED"]);
    assert_eq!(output[0]["protocolVersion"], "1.0");
    assert!(output[2]["delta"].as_str().unwrap().contains("OWN_BOT_REPLY"));
    assert_eq!(output[4]["outcome"]["type"], "success");
    let history = f.chat.ctx.session_manager.webchat_history(&session_id(&f.user, "worker", "thread")).await.unwrap();
    assert_eq!(history.iter().filter(|row| row.message.role == "assistant" && row.message.content.contains("OWN_BOT_REPLY")).count(), 1);
    let duplicate = app.oneshot(f.request(Some(&f.token), serde_json::to_value(f.input()).unwrap())).await.unwrap();
    assert_eq!(duplicate.status(), StatusCode::CONFLICT);
}

#[tokio::test]
async fn invalid_body_and_body_limit_refused_before_stream() {
    let f = Fixture::new(UserRole::Admin).await;
    let app = router(f.chat.clone());
    assert_eq!(app.clone().oneshot(f.request(Some(&f.token), json!({}))).await.unwrap().status(), StatusCode::BAD_REQUEST);
    assert_eq!(app.oneshot(f.request(Some(&f.token), json!({"padding":"x".repeat(MAX_BODY)}))).await.unwrap().status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[test]
fn conversation_namespace_is_per_user_agent_and_exact_thread() {
    let sid = session_id("u", "worker", "你好:thread");
    assert_ne!(sid, session_id("v", "worker", "你好:thread"));
    assert_ne!(sid, session_id("u", "other", "你好:thread"));
    assert_ne!(sid, session_id("u", "worker", "你好thread"));
    assert!(owns_webchat_session(&sid, &webchat_owner_tag("u")));
    assert!(is_session(&sid));
    assert!(!is_session("webchat:webchat:tag:ag-ui-evil:thread"));
}

#[tokio::test]
async fn approval_interrupt_and_authorized_resume_preserve_original_turn() {
    approval_resume_case(UserRole::Admin, "mcp_call", false, true, false).await;
}

#[tokio::test]
async fn dashboard_only_external_approval_resumes_original_pipeline() {
    approval_resume_case(UserRole::Admin, "memory_forget_source", true, true, false).await;
}

#[tokio::test]
async fn non_admin_can_confirm_dashboard_approval_and_resume() {
    approval_resume_case(UserRole::Employee, "mcp_call", true, true, false).await;
}

#[tokio::test]
async fn non_admin_can_confirm_dashboard_only_denial_and_resume() {
    approval_resume_case(UserRole::Employee, "memory_forget_source", true, false, false).await;
}

#[tokio::test]
async fn externally_decided_interrupt_survives_original_card_deadline() {
    approval_resume_case(UserRole::Employee, "memory_forget_source", true, true, true).await;
}

async fn approval_resume_case(role: UserRole, kind: &str, external: bool, approve: bool, after_expiry: bool) {
    let f = Fixture::new(role).await;
    f.chat.user_db.bind_agent(&f.user, "worker", AccessLevel::Operator).unwrap();
    let state = f.state();
    let broker = state.chat.approvals.clone().unwrap();
    let sid = session_id(&f.user, "worker", "thread");
    let dashboard = if external {
        let admin = f.chat.user_db.create_user("decider@example.test", "Decider", "AGUI-admin-password-123", UserRole::Admin).unwrap();
        let mut context = duduclaw_auth::UserContext::admin_fallback();
        context.user_id = admin.id.clone();
        context.email = admin.email;
        let handler = crate::handlers::MethodHandler::new(f.home.path().to_path_buf()).await;
        Some((admin.id, context, handler))
    } else { None };
    let approval = crate::approval::scope_turn(&sid, "host-turn", broker.request("worker", kind, "private args", json!({"secret":"not-in-stream"}), if after_expiry { 5 } else { 120 })).await.unwrap();
    let mut seam = crate::agent_channels::e2e_seam::arm_waiting(f.home.path());
    let (connection, mut rx) = f.connection(f.input());
    let (incoming_tx, mut incoming_rx) = mpsc::channel(1);
    let waiting = Arc::new(AtomicBool::new(false));
    let waiting_worker = waiting.clone();
    let user = f.user.clone();
    let sid_worker = sid.clone();
    let broker_worker = broker.clone();
    let worker = tokio::spawn(async move {
        let (result, cleanup) = crate::channel_reply::with_delivery_cleanup(
            run::execute(&state, &broker_worker, &user, "worker", &sid_worker, "host-turn", "hello", connection, &mut incoming_rx, &waiting_worker, Duration::from_secs(1830)),
        ).await;
        cleanup.unwrap();
        result
    });
    for expected in ["RUN_STARTED", "STATE_SNAPSHOT", "MESSAGES_SNAPSHOT"] {
        let event = frame(&mut rx).await;
        assert_eq!(event["type"], expected, "unexpected approval frame: {event}");
    }
    let terminal = frame(&mut rx).await;
    assert_eq!(terminal["outcome"]["type"], "interrupt", "unexpected approval frame: {terminal}");
    assert_eq!(terminal["outcome"]["interrupts"][0]["id"], approval.as_str(), "unexpected approval frame: {terminal}");
    assert!(!terminal.to_string().contains("private args"));
    assert!(!terminal.to_string().contains("not-in-stream"));
    if let Some((admin, context, handler)) = dashboard {
        let decision = handler.handle_approvals_decide(json!({"id":approval.as_str(), "approve":approve}), &context).await;
        assert!(matches!(decision, crate::protocol::WsFrame::Response { ok: true, .. }), "{decision:?}");
        assert_eq!(broker.get(&approval).await.unwrap().unwrap().decided_by,
            Some(format!("dashboard:{admin}")));
    }
    if after_expiry {
        tokio::time::sleep(Duration::from_millis(5100)).await;
        assert!(!worker.is_finished(), "a timely external decision must survive the old pending deadline");
    }
    let mut resume = f.input();
    resume.run_id = "resumed".into();
    resume.resume = serde_json::from_value(json!([{"interruptId":approval.as_str(),"status":"resolved","payload":{"approved":approve}}])).unwrap();
    let (next, mut resumed) = f.connection(resume);
    incoming_tx.send(next).await.unwrap();
    let event = frame(&mut resumed).await;
    assert_eq!(event["type"], "RUN_STARTED", "unexpected resume frame: {event}");
    let turn = tokio::time::timeout(Duration::from_secs(30), seam.entered.recv()).await.unwrap().unwrap();
    turn.release.send(()).unwrap();
    for expected in ["TEXT_MESSAGE_START", "TEXT_MESSAGE_CONTENT", "TEXT_MESSAGE_END"] {
        let event = frame(&mut resumed).await;
        assert_eq!(event["type"], expected, "unexpected resume frame: {event}");
    }
    let terminal = frame(&mut resumed).await;
    assert_eq!(terminal["outcome"]["type"], "success", "unexpected resume frame: {terminal}");
    assert!(worker.await.unwrap());
    assert_eq!(broker.get(&approval).await.unwrap().unwrap().status,
        if approve { crate::approval::ApprovalStatus::Approved } else { crate::approval::ApprovalStatus::Denied });
    if external {
        assert!(broker.get(&approval).await.unwrap().unwrap().decided_by.unwrap().strip_prefix("dashboard:").is_some());
    }
}

#[tokio::test]
async fn resume_authorization_denies_dashboard_only_other_kinds_and_non_admin() {
    let f = Fixture::new(UserRole::Admin).await;
    let state = f.state();
    let broker = state.chat.approvals.clone().unwrap();
    for kind in ["memory_forget_source", "responsibility_operator_change", "unknown_kind"] {
        let id = crate::approval::scope_turn("resume-session", "resume-turn",
            broker.request("worker", kind, "test", json!({}), 120)).await.unwrap();
        let record = broker.get(&id).await.unwrap().unwrap();
        assert!(!run::may_decide(&record, true));
        let mut input = f.input();
        input.resume = serde_json::from_value(json!([{"interruptId":id.as_str(), "status":"cancelled"}])).unwrap();
        let (connection, _rx) = f.connection(input);
        assert_eq!(run::decide_resume(&state, &broker, &f.user, "worker", "resume-session", "resume-turn", &connection, &[record], &mut HashMap::new()).await, Err("approval_forbidden".into()));
        assert_eq!(broker.get(&id).await.unwrap().unwrap().status, crate::approval::ApprovalStatus::Pending);
    }
    let id = crate::approval::scope_turn("resume-session", "resume-turn",
        broker.request("worker", "mcp_call", "test", json!({}), 120)).await.unwrap();
    assert!(!run::may_decide(&broker.get(&id).await.unwrap().unwrap(), false));
}

#[tokio::test]
async fn resumed_decision_cannot_change_after_atomic_success() {
    let f = Fixture::new(UserRole::Admin).await;
    let state = f.state();
    let broker = state.chat.approvals.clone().unwrap();
    let id = crate::approval::scope_turn("resume-session", "resume-turn",
        broker.request("worker", "mcp_call", "test", json!({}), 120)).await.unwrap();
    let record = broker.get(&id).await.unwrap().unwrap();
    let mut input = f.input();
    input.resume = serde_json::from_value(json!([{"interruptId":id.as_str(),"status":"resolved","payload":{"approved":true}}])).unwrap();
    let mut accepted = HashMap::new();
    let (connection, _rx) = f.connection(input.clone());
    run::decide_resume(&state, &broker, &f.user, "worker", "resume-session", "resume-turn", &connection, &[record.clone()], &mut accepted).await.unwrap();
    input.resume[0].payload = Some(json!({"approved":false}));
    let (changed, _rx) = f.connection(input);
    assert_eq!(run::decide_resume(&state, &broker, &f.user, "worker", "resume-session", "resume-turn", &changed, &[record], &mut accepted).await, Err("resume_decision_changed".into()));
}

#[tokio::test]
async fn error_path_has_no_success_terminal() {
    let f = Fixture::new(UserRole::Admin).await;
    let (connection, mut rx) = f.connection(f.input());
    let task = tokio::spawn(run::reject(connection, "stale_or_unknown_interrupt"));
    assert_eq!(frame(&mut rx).await["type"], "RUN_STARTED");
    let failure = frame(&mut rx).await;
    assert_eq!(failure["type"], "RUN_ERROR");
    assert_eq!(failure["code"], "stale_or_unknown_interrupt");
    task.await.unwrap();
    assert!(rx.recv().await.is_none());
}

#[tokio::test]
async fn disconnected_stream_releases_run_slot_and_withdraws_approvals() {
    let f = Fixture::new(UserRole::Admin).await;
    let state = f.state();
    let broker = state.chat.approvals.clone().unwrap();
    let sid = session_id(&f.user, "worker", "thread");
    let id = crate::approval::scope_turn(&sid, "host-turn", broker.request("worker", "mcp_call", "test", json!({}), 120)).await.unwrap();
    let (connection, rx) = f.connection(f.input());
    drop(rx);
    let (_tx, incoming) = mpsc::channel(1);
    let lease = RunLease { state: state.clone(), sid: sid.clone() };
    run::start(state, broker.clone(), lease, f.user.clone(), "worker".into(), sid, "host-turn".into(), format!("user:{}", f.user), "hello".into(), connection, incoming, Arc::new(AtomicBool::new(false)), Duration::from_secs(1830)).await;
    assert_eq!(broker.get(&id).await.unwrap().unwrap().status, crate::approval::ApprovalStatus::Denied);
}

#[tokio::test]
async fn every_sse_connection_including_errors_counts_toward_limit() {
    let f = Fixture::new(UserRole::Admin).await;
    let app = router(f.chat.clone());
    let first = app.clone().oneshot(f.request(Some(&f.token), serde_json::to_value(f.input()).unwrap())).await.unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    let mut input = f.input();
    input.run_id = "second".into();
    let second = app.clone().oneshot(f.request(Some(&f.token), serde_json::to_value(input.clone()).unwrap())).await.unwrap();
    assert_eq!(second.status(), StatusCode::OK);
    input.run_id = "third".into();
    let third = app.oneshot(f.request(Some(&f.token), serde_json::to_value(input).unwrap())).await.unwrap();
    assert_eq!(third.status(), StatusCode::TOO_MANY_REQUESTS);
    drop(first);
    drop(second);
}

#[tokio::test]
async fn self_approval_policy_blocks_approve_but_allows_deny() {
    let f = Fixture::new(UserRole::Admin).await;
    std::fs::write(f.home.path().join("config.toml"), "[approval]\nforbid_self_approval = true\n").unwrap();
    let state = f.state();
    let broker = state.chat.approvals.clone().unwrap();
    let id = crate::on_behalf_of::scope_first(Some(format!("user:{}", f.user)),
        crate::approval::scope_turn("resume-session", "resume-turn",
            broker.request("worker", "mcp_call", "test", json!({}), 120))).await.unwrap();
    let record = broker.get(&id).await.unwrap().unwrap();
    let mut input = f.input();
    input.resume = serde_json::from_value(json!([{"interruptId":id.as_str(),"status":"resolved","payload":{"approved":true}}])).unwrap();
    let (connection, _rx) = f.connection(input.clone());
    assert_eq!(run::decide_resume(&state, &broker, &f.user, "worker", "resume-session", "resume-turn", &connection, &[record.clone()], &mut HashMap::new()).await, Err("self_approval_forbidden".into()));
    input.resume[0].payload = Some(json!({"approved":false}));
    let (connection, _rx) = f.connection(input);
    run::decide_resume(&state, &broker, &f.user, "worker", "resume-session", "resume-turn", &connection, &[record], &mut HashMap::new()).await.unwrap();
    assert_eq!(broker.get(&id).await.unwrap().unwrap().status, crate::approval::ApprovalStatus::Denied);
}

#[path = "admission_tests.rs"]
mod admission;

#[tokio::test]
async fn external_confirmation_requires_matching_result_origin_and_live_access() {
    let f = Fixture::new(UserRole::Employee).await;
    f.chat.user_db.bind_agent(&f.user, "worker", AccessLevel::Operator).unwrap();
    let state = f.state();
    let broker = state.chat.approvals.clone().unwrap();
    let id = crate::approval::scope_turn("resume-session", "resume-turn",
        broker.request("worker", "mcp_call", "test", json!({}), 120)).await.unwrap();
    let card = broker.get(&id).await.unwrap().unwrap();
    let mut input = f.input();
    input.resume = serde_json::from_value(json!([{"interruptId":id.as_str(), "status":"resolved", "payload":{"approved":true}}])).unwrap();
    let (connection, _rx) = f.connection(input.clone());
    assert_eq!(run::decide_resume(&state, &broker, &f.user, "worker", "resume-session", "resume-turn",
        &connection, &[card.clone()], &mut HashMap::new()).await, Err("approval_forbidden".into()));
    broker.decide(&id, false, "dashboard:admin").await.unwrap();
    assert_eq!(run::decide_resume(&state, &broker, &f.user, "worker", "resume-session", "resume-turn",
        &connection, &[card.clone()], &mut HashMap::new()).await, Err("resume_decision_changed".into()));
    input.resume[0].payload = Some(json!({"approved":false}));
    let (connection, _rx) = f.connection(input);
    assert_eq!(run::decide_resume(&state, &broker, &f.user, "worker", "other-session", "resume-turn",
        &connection, &[card.clone()], &mut HashMap::new()).await, Err("stale_interrupt".into()));
    f.chat.user_db.set_user_status(&f.user, duduclaw_auth::UserStatus::Suspended).unwrap();
    assert_eq!(run::decide_resume(&state, &broker, &f.user, "worker", "resume-session", "resume-turn",
        &connection, &[card], &mut HashMap::new()).await, Err("authorization_changed".into()));
    assert_eq!(broker.get(&id).await.unwrap().unwrap().decided_by.as_deref(), Some("dashboard:admin"));
}

#[test]
fn web_lifetime_error_names_the_web_cap_and_suggests_background_work() {
    let event = run::failure("run_timeout");
    assert_eq!(event["code"], "run_timeout");
    let message = event["message"].as_str().unwrap();
    assert!(message.contains("網頁對話") && message.contains("設定的網頁對話執行時間上限") && message.contains("背景任務"));
    assert!(!run::failure("runtime_failed")["message"].as_str().unwrap().contains("15 分鐘"));
}

mod timeout_tests {
    use super::*;

    #[tokio::test]
    async fn employee_five_minute_limit_expires_after_delivery_grace() {
        let f = Fixture::new(UserRole::Admin).await;
        let path = f.home.path().join("agents/worker/agent.toml");
        let mut table: toml::Table = std::fs::read_to_string(&path).unwrap().parse().unwrap();
        table.insert("runtime".into(), toml::Value::Table(
            toml::from_str("provider='claude'\ntimeout_secs=300").unwrap()));
        std::fs::write(&path, toml::to_string(&table).unwrap()).unwrap();
        assert_eq!(crate::runtime_config::claude_timeout_secs(f.home.path(), Some(path.parent().unwrap())), 300);
        let state = f.state();
        let broker = state.chat.approvals.clone().unwrap();
        let sid = session_id(&f.user, "worker", "thread");
        let mut seam = crate::agent_channels::e2e_seam::arm_waiting(f.home.path());
        let (connection, mut rx) = f.connection(f.input());
        let (_incoming_tx, mut incoming) = mpsc::channel(1);
        let user = f.user.clone();
        let worker = tokio::spawn(async move {
            run::execute(&state, &broker, &user, "worker", &sid, "timeout-turn", "hello",
                connection, &mut incoming, &AtomicBool::new(false), Duration::from_secs(330)).await
        });
        assert_eq!(frame(&mut rx).await["type"], "RUN_STARTED");
        let _blocked_turn = tokio::time::timeout(Duration::from_secs(30), seam.entered.recv()).await.unwrap().unwrap();
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(329)).await;
        tokio::task::yield_now().await;
        assert!(!worker.is_finished());
        assert!(rx.try_recv().is_err());
        tokio::time::advance(Duration::from_secs(1)).await;
        let event = frame(&mut rx).await;
        assert_eq!(event["code"], "run_timeout", "{event}");
        assert!(!worker.await.unwrap());
    }
}

#[test]
fn webchat_deadline_covers_resolved_employee_timeout_and_global_ceiling() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("agents/anna");
    std::fs::create_dir_all(&dir).unwrap();
    for (employee, expected) in [("timeout_secs=300", 330), ("", 1830)] {
        std::fs::write(dir.join("agent.toml"), format!("[runtime]\nprovider='claude'\n{employee}\n")).unwrap();
        assert_eq!(run_lifetime(home.path(), "anna").as_secs(), expected);
        for max in [600, 7200, 14400] {
            std::fs::write(home.path().join("config.toml"), format!("[runtime]\nmax_timeout_secs={max}\n")).unwrap();
            assert_eq!(run_lifetime(home.path(), "anna").as_secs(), expected.min(max + 30));
        }
        std::fs::remove_file(home.path().join("config.toml")).unwrap();
    }
    std::fs::write(dir.join("agent.toml"), "[runtime]\ntimeout_secs=14000\n").unwrap();
    for max in [600, 7200, 14400] {
        std::fs::write(home.path().join("config.toml"), format!("[runtime]\nmax_timeout_secs={max}\n")).unwrap();
        assert!(run_lifetime(home.path(), "anna").as_secs() <= max + 30);
    }
}

#[tokio::test]
async fn member_key_bearer_has_live_provenance_and_is_revocable() {
    let f = Fixture::new(UserRole::Employee).await;
    std::fs::write(f.home.path().join("config.toml"), "[member_api_keys]\nenabled=true").unwrap();
    let epoch = f.chat.user_db.get_user(&f.user).unwrap().unwrap().credential_epoch;
    let key = f.chat.user_db.member_key_create(&f.user, "ag-ui", 1, epoch, false, &[]).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("authorization", format!("Bearer {}", key.secret).parse().unwrap());
    let identity = authenticate(&f.chat, &headers).await.unwrap();
    assert!(matches!(&identity, ChatCredential::Member(_)));
    assert_eq!(identity.user_id(), f.user);
    f.chat.user_db.member_key_revoke_own(&f.user, &key.info.id).unwrap();
    assert!(authenticate(&f.chat, &headers).await.is_err());
    assert_eq!(f.chat.chat_credential_validity(Some(&identity), true).await,
        crate::handlers::live_context::SocketValidity::Revoked);
}

#[tokio::test(flavor = "current_thread")]
async fn entry_refusal_blocks_ag_ui_start_and_positive_resume_but_not_denial() {
    for broken in [false, true] {
        let f = Fixture::new(UserRole::Admin).await;
        let state = f.state();
        let broker = state.chat.approvals.clone().unwrap();
        let sid = session_id(&f.user, "worker", "thread");
        let id = crate::approval::scope_turn(&sid, "resume-turn",
            broker.request("worker", "mcp_call", "test", json!({}), 120)).await.unwrap();
        let record = broker.get(&id).await.unwrap().unwrap();
        let path = f.home.path().join("agents/worker/agent.toml");
        let mut doc: toml::Value = std::fs::read_to_string(&path).unwrap().parse().unwrap();
        doc["model"]["preferred"] = toml::Value::String("gpt-5.4".into());
        doc.as_table_mut().unwrap().insert("runtime".into(), toml::Value::Table(toml::map::Map::from_iter([
            ("provider".into(), toml::Value::String("grok".into()))])));
        std::fs::write(path, if broken { "[model".into() } else { toml::to_string(&doc).unwrap() }).unwrap();
        let before = crate::model_call_probe::calls();
        let response = router(f.chat.clone()).oneshot(f.request(Some(&f.token), serde_json::to_value(f.input()).unwrap())).await.unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let bytes = to_bytes(response.into_body(), MAX_BODY).await.unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        let code = if broken { "agent_config_unreadable" } else { "model_provider_mismatch" };
        assert!(value["message"].as_str().unwrap().contains(code));
        let mut input = f.input();
        input.resume = serde_json::from_value(json!([{"interruptId":id.as_str(),"status":"resolved","payload":{"approved":true}}])).unwrap();
        let (connection, _rx) = f.connection(input.clone());
        let mut accepted = HashMap::new();
        let error = run::decide_resume(&state, &broker, &f.user, "worker", &sid, "resume-turn", &connection, &[record.clone()], &mut accepted).await.unwrap_err();
        assert!(matches!(error, run::ResumeError::Entry(ref text) if text.contains(code)));
        assert!(accepted.is_empty());
        assert_eq!(broker.get(&id).await.unwrap().unwrap().status, crate::approval::ApprovalStatus::Pending);
        input.resume[0].payload = Some(json!({"approved":false}));
        let (connection, _rx) = f.connection(input);
        run::decide_resume(&state, &broker, &f.user, "worker", &sid, "resume-turn", &connection, &[record], &mut accepted).await.unwrap();
        assert_eq!(broker.get(&id).await.unwrap().unwrap().status, crate::approval::ApprovalStatus::Denied);
        assert_eq!(crate::model_call_probe::calls(), before);
        assert!(state.chat.ctx.session_manager.get_messages(&sid).await.unwrap().is_empty());
        crate::channel_reply::entry_gate_test_helpers::assert_no_saved_attachments(f.home.path());
    }
}
