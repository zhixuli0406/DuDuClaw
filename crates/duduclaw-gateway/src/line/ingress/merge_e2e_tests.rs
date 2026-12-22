//! B10 end to end: signed webhooks → durable inbox → real workers → fake
//! LINE API. Messages sent while the first turn runs are answered in one
//! turn, with the newest message's reply token, and none needs a Push.

use super::*;
use crate::decision_notify::native_loop_fixture::{NativeCuFixture, install_named_job};
use crate::test_channel_provider::TestChannelProvider;
use base64::Engine;

fn one_to_one(id: &str, text: &str) -> serde_json::Value {
    serde_json::json!({
        "destination": "line-bot-A",
        "events": [{
            "type": "message",
            "webhookEventId": id,
            "replyToken": format!("reply-{id}"),
            "deliveryContext": {"isRedelivery": false},
            "source": {"type": "user", "userId": "human-1"},
            "message": {"type": "text", "id": id, "text": text}
        }]
    })
}

async fn send(state: &LineState, value: &serde_json::Value) -> StatusCode {
    let bytes = serde_json::to_vec(value).unwrap();
    let mut mac = HmacSha256::new_from_slice(b"isolated-line-secret").unwrap();
    mac.update(&bytes);
    let mut headers = HeaderMap::new();
    headers.insert(
        "x-line-signature",
        base64::engine::general_purpose::STANDARD
            .encode(mac.finalize().into_bytes())
            .parse()
            .unwrap(),
    );
    handle_line_webhook(state.clone(), &headers, Bytes::from(bytes)).await
}

async fn wait_until<F: Fn(&[crate::channel_ingress::IngressRow]) -> bool>(state: &LineState, done: F) {
    tokio::time::timeout(TEST_WAIT, async {
        loop {
            let rows = state.ingress.as_ref().unwrap().list().await.unwrap();
            if done(&rows) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("LINE worker did not reach the expected state");
}

fn status<'a>(rows: &'a [crate::channel_ingress::IngressRow], id: &str) -> &'a str {
    rows.iter()
        .find(|r| r.event_id == id)
        .map(|r| r.status.as_str())
        .unwrap_or("")
}

async fn line_fixture(provider: &TestChannelProvider, conversation: &str) -> (NativeCuFixture, LineState) {
    let fixture = NativeCuFixture::new(&provider.token).await;
    std::fs::write(
        fixture.home.path().join("config.toml"),
        format!(
            "[channels]\nline_channel_token='{}'\nline_channel_secret='isolated-line-secret'\n",
            provider.token
        ),
    )
    .unwrap();
    let agent_path = fixture.home.path().join("agents/alice/agent.toml");
    let existing: toml::Table = std::fs::read_to_string(&agent_path).unwrap().parse().unwrap();
    let mut agent = toml::toml! {
        [agent]
        name="alice"
        display_name="Alice"
        role="main"
        status="active"
        trigger="@alice"
        reports_to=""
        icon="fixture"
        [model]
        preferred="fixture"
        fallback="fixture"
        account_pool=[]
        [container]
        timeout_ms=1000
        [heartbeat]
        enabled=false
        interval_seconds=3600
        max_concurrent_runs=1
        cron=""
        [budget]
        monthly_limit_cents=5000
        warn_threshold_percent=80
        hard_stop=true
        [permissions]
        can_create_agents=false
        can_send_cross_agent=false
        can_modify_own_skills=false
        can_modify_own_soul=false
        can_schedule_tasks=false
        allowed_channels=["line"]
        [evolution]
        enabled=false
    };
    agent.insert("capabilities".into(), existing["capabilities"].clone());
    std::fs::write(agent_path, toml::to_string(&agent).unwrap()).unwrap();
    fixture.ctx.registry.write().await.scan().await.unwrap();
    super::f2_tests::bind_ingress_fixture(fixture.home.path(), "line-bot-A", "human-1", conversation, "alice");
    let state = LineState {
        home_dir: fixture.home.path().to_path_buf(),
        ctx: fixture.ctx.clone(),
        http: reqwest::Client::new(),
        channel_status: fixture.ctx.channel_status.clone(),
        event_tx: fixture.ctx.event_tx.clone(),
        ingress: Some(Arc::new(
            crate::channel_ingress::IngressStore::open(fixture.home.path()).unwrap(),
        )),
    };
    (fixture, state)
}

#[tokio::test]
async fn messages_sent_during_a_turn_are_answered_together_with_the_newest_token() {
    let provider = TestChannelProvider::start().await;
    let (_fixture, state) = line_fixture(&provider, "human-1").await;
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let (e, r) = (entered.clone(), release.clone());
    let _first = install_named_job(&provider.token, "第一則", async move {
        e.notify_one();
        r.notified().await;
    });
    let combined = super::merge::combined_text(
        crate::trigger_route::texts::Lang::ZhTw,
        &["第二則".into(), "第三則".into(), "第四則".into()],
    );
    let merged_turns = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = merged_turns.clone();
    let _merged = install_named_job(&provider.token, &combined, async move {
        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    });

    assert_eq!(send(&state, &one_to_one("m1", "第一則")).await, StatusCode::OK);
    let worker = tokio::spawn(drain_line_ingress(state.clone()));
    tokio::time::timeout(TEST_WAIT, entered.notified()).await.unwrap();
    for (id, text) in [("m2", "第二則"), ("m3", "第三則"), ("m4", "第四則")] {
        assert_eq!(send(&state, &one_to_one(id, text)).await, StatusCode::OK);
    }
    // Every waiting message has its snapshot before the first turn ends.
    wait_until(&state, |rows| rows.iter().filter(|r| r.revision != "pending").count() == 4).await;
    release.notify_one();
    wait_until(&state, |rows| status(rows, "m2") == "completed").await;
    worker.abort();

    let rows = state.ingress.as_ref().unwrap().list().await.unwrap();
    assert_eq!(status(&rows, "m1"), "completed");
    assert_eq!(status(&rows, "m3"), "merged");
    assert_eq!(status(&rows, "m4"), "merged");
    assert_eq!(merged_turns.load(std::sync::atomic::Ordering::SeqCst), 1, "one turn for three messages");
    let requests = provider.requests();
    let replies: Vec<_> = requests
        .iter()
        .filter(|r| r.path.ends_with("/message/reply"))
        .map(|r| r.body["replyToken"].as_str().unwrap_or("").to_string())
        .collect();
    assert_eq!(replies, vec!["reply-m1", "reply-m4"], "the newest token answers the folded turn");
    assert!(
        !requests.iter().any(|r| r.path.ends_with("/message/push")),
        "nothing needed the Push quota"
    );
}

#[tokio::test]
async fn a_group_burst_is_still_answered_one_by_one() {
    let provider = TestChannelProvider::start().await;
    let (_fixture, state) = line_fixture(&provider, "G1").await;
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let (e, r) = (entered.clone(), release.clone());
    let _first = install_named_job(&provider.token, "群組一", async move {
        e.notify_one();
        r.notified().await;
    });
    let _second = install_named_job(&provider.token, "群組二", async {});
    let _third = install_named_job(&provider.token, "群組三", async {});
    let group = |id: &str, text: &str| {
        let mut v = one_to_one(id, text);
        v["events"][0]["source"] = serde_json::json!({"type": "group", "groupId": "G1", "userId": "human-1"});
        v
    };
    assert_eq!(send(&state, &group("g1", "群組一")).await, StatusCode::OK);
    let worker = tokio::spawn(drain_line_ingress(state.clone()));
    tokio::time::timeout(TEST_WAIT, entered.notified()).await.unwrap();
    assert_eq!(send(&state, &group("g2", "群組二")).await, StatusCode::OK);
    assert_eq!(send(&state, &group("g3", "群組三")).await, StatusCode::OK);
    wait_until(&state, |rows| rows.iter().filter(|r| r.revision != "pending").count() == 3).await;
    release.notify_one();
    wait_until(&state, |rows| ["g1", "g2", "g3"].iter().all(|id| status(rows, id) == "completed")).await;
    worker.abort();
}

#[tokio::test(flavor = "current_thread")]
async fn rm246_public_trigger_in_line_group_requires_current_route_and_addressing() {
    use crate::agent_channels::e2e_seam;
    use crate::channel_reply::entry_gate_test_helpers::{
        assert_no_saved_attachments, require_fixture_route,
    };
    use crate::trigger_route::{SenderAccess, TriggerRoute, decide};
    use duduclaw_auth::{AccessLevel, UserDb, UserRole};

    const DESTINATION: &str = "line-bot-A";
    const CONVERSATION: &str = "line:G1";
    const SENDER: &str = "human-1";
    const REQUEST: &str = "@alice 整理本週報表";

    let provider = TestChannelProvider::start().await;
    let (fixture, state) = line_fixture(&provider, "G1").await;
    let home = fixture.home.path();
    super::f2_tests::edit_agent(home, "alice", |cfg| {
        cfg["agent"]["role"] = toml::Value::String("specialist".into());
        cfg["model"]["preferred"] = toml::Value::String("gpt-5.4".into());
        cfg["model"]["fallback"] = toml::Value::String("gpt-5.4".into());
        cfg.insert(
            "runtime".into(),
            toml::Value::Table(toml::toml! { provider = "codex" }),
        );
        cfg.insert(
            "channels".into(),
            toml::Value::Table(toml::toml! { public_trigger = true }),
        );
    });
    crate::trigger_route::tests::write_agent(
        &home.join("agents"),
        "other-public",
        "Other Public",
        "@other-public",
        "specialist",
        "\n[channels]\npublic_trigger = true\n",
    );
    state.ctx.registry.write().await.scan().await.unwrap();
    state
        .ctx
        .channel_settings
        .set("line", "G1", keys::MENTION_ONLY, "true")
        .await
        .unwrap();

    let users = UserDb::new(&home.join("users.db")).unwrap();
    let other = users
        .create_user(
            "other-line@example.test",
            "Other sender",
            "Synthetic-12345",
            UserRole::Employee,
        )
        .unwrap();
    users
        .bind_channel_identity(&other.id, "line", "human-2", true)
        .unwrap();
    users
        .bind_agent(&other.id, "alice", AccessLevel::Operator)
        .unwrap();
    let route = require_fixture_route(
        &state.ctx,
        "line",
        DESTINATION,
        CONVERSATION,
        SENDER,
        "alice",
    )
    .await;
    let stamp = route.stamp();
    let local_session = route.session_id();

    // Public callability exists at the selector, independently of admission.
    {
        let registry = state.ctx.registry.read().await;
        let visitor = SenderAccess::unmapped();
        assert!(matches!(decide(&registry, REQUEST, &visitor, None),
            TriggerRoute::Routed { agent, bare: false } if agent == "alice"));
        assert!(
            matches!(decide(&registry, "@other-public 整理本週報表", &visitor, None),
            TriggerRoute::Routed { agent, bare: false } if agent == "other-public")
        );
    }

    let event = |id: &str, destination: &str, group: &str, sender: &str, text: &str| {
        let mut envelope = one_to_one(id, text);
        envelope["destination"] = serde_json::json!(destination);
        envelope["events"][0]["source"] =
            serde_json::json!({"type":"group","groupId":group,"userId":sender});
        envelope
    };
    let file_event = |id: &str, destination: &str, group: &str, sender: &str| {
        let mut envelope = event(id, destination, group, sender, "");
        envelope["events"][0]["message"] =
            serde_json::json!({"type":"file","id":id,"fileName":"fixture.pdf"});
        envelope["events"][0].clone()
    };
    let assert_no_media = || {
        assert_no_saved_attachments(home);
        for employee in ["alice", "other-public"] {
            let path = home.join("agents").join(employee).join("attachments");
            assert!(!path.exists() || std::fs::read_dir(path).unwrap().next().is_none());
        }
    };
    let storage = state.ingress.as_ref().unwrap();
    let models = crate::model_call_probe::calls();
    let mut waiting = e2e_seam::arm_waiting(home);
    for (id, destination, group, sender) in [
        ("unbound", DESTINATION, "G2", SENDER),
        ("wrong-app", "line-bot-B", "G1", SENDER),
        ("wrong-sender", DESTINATION, "G1", "human-2"),
    ] {
        let mut envelope = event(id, destination, group, sender, REQUEST);
        envelope["events"].as_array_mut().unwrap().push(file_event(
            &format!("{id}-file"),
            destination,
            group,
            sender,
        ));
        assert_eq!(send(&state, &envelope).await, StatusCode::OK);
        assert!(
            storage.list().await.unwrap().is_empty(),
            "{id} must not enter the inbox"
        );
    }

    let worker = tokio::spawn(drain_line_ingress(state.clone()));
    // These pass explicit route admission but do not address the bound
    // employee. Wait for the worker, not just the webhook ACK.
    for (id, text) in [
        ("plain", "群組中的一般訊息"),
        ("other-employee", "@other-public 整理本週報表"),
    ] {
        let envelope = event(id, DESTINATION, "G1", SENDER, text);
        assert_eq!(send(&state, &envelope).await, StatusCode::OK);
        wait_until(&state, |rows| status(rows, id) == "completed").await;
    }
    let mut envelope = event("not-addressed-file", DESTINATION, "G1", SENDER, "");
    envelope["events"][0] = file_event("not-addressed-file", DESTINATION, "G1", SENDER);
    assert_eq!(send(&state, &envelope).await, StatusCode::OK);
    wait_until(&state, |rows| {
        status(rows, "not-addressed-file") == "completed"
    })
    .await;
    assert!(matches!(
        waiting.entered.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
    assert!(e2e_seam::take_attendance(home).is_empty());
    assert!(
        state
            .ctx
            .session_manager
            .list_sessions(None, 20)
            .await
            .unwrap()
            .is_empty()
    );
    assert_no_media();
    let requests = provider.requests();
    assert!(
        requests.is_empty(),
        "ignored entries must not download files or send replies"
    );
    assert_eq!(crate::model_call_probe::calls(), models);

    let allowed = event("authorized", DESTINATION, "G1", SENDER, REQUEST);
    assert_eq!(send(&state, &allowed).await, StatusCode::OK);
    let turn = tokio::time::timeout(TEST_WAIT, waiting.entered.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(turn.session_id, local_session);
    turn.release.send(()).unwrap();
    wait_until(&state, |rows| status(rows, "authorized") == "completed").await;

    let observations = e2e_seam::take_attendance(home);
    assert_eq!(observations.len(), 1);
    assert_eq!(observations[0].agent, "alice");
    assert_eq!(observations[0].session, local_session);
    assert_eq!(
        state
            .ctx
            .session_manager
            .session_agent(&local_session)
            .await
            .unwrap()
            .as_deref(),
        Some("alice")
    );
    assert!(route.allows_session(&state.ctx, CONVERSATION).await);
    let generation = state
        .ctx
        .session_manager
        .turn_generation(&local_session)
        .await
        .unwrap()
        .unwrap();
    let requests = provider.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert!(requests[0].path.ends_with("/message/reply"));
    assert_eq!(requests[0].body["replyToken"], "reply-authorized");
    assert!(
        requests[0].body["messages"][0]["text"]
            .as_str()
            .unwrap()
            .contains("OWN_BOT_REPLY agent=alice")
    );

    let stored_count = storage.list().await.unwrap().len();
    let messages = state
        .ctx
        .session_manager
        .get_messages(&local_session)
        .await
        .unwrap()
        .len();
    users.unbind_channel_identity("line", SENDER).unwrap();
    assert!(!route.current(&state.ctx).await);
    let former_event: LineEvent = serde_json::from_value(allowed["events"][0].clone()).unwrap();
    assert!(
        super::stamped_route(
            &state,
            &former_event,
            &serde_json::json!({
                "destination":DESTINATION,"route_revision":stamp,
            })
        )
        .await
        .is_err()
    );
    let mut revoked = event("revoked", DESTINATION, "G1", SENDER, REQUEST);
    revoked["events"].as_array_mut().unwrap().push(file_event(
        "revoked-file",
        DESTINATION,
        "G1",
        SENDER,
    ));
    assert_eq!(send(&state, &revoked).await, StatusCode::OK);
    assert_eq!(storage.list().await.unwrap().len(), stored_count);
    assert!(matches!(
        waiting.entered.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
    assert!(e2e_seam::take_attendance(home).is_empty());
    assert_eq!(
        provider.requests().len(),
        requests.len(),
        "no new reply or media read"
    );
    assert_eq!(
        state
            .ctx
            .session_manager
            .get_messages(&local_session)
            .await
            .unwrap()
            .len(),
        messages
    );
    assert_eq!(
        state
            .ctx
            .session_manager
            .turn_generation(&local_session)
            .await
            .unwrap()
            .as_deref(),
        Some(generation.as_str())
    );
    assert_eq!(
        state
            .ctx
            .session_manager
            .list_sessions(None, 20)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_no_media();
    assert_eq!(crate::model_call_probe::calls(), models);

    worker.abort();
    let _ = worker.await;
}
