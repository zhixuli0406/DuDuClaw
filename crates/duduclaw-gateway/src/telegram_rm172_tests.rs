//! RM-172: the shared Telegram bot routes a staff member whose Telegram
//! identity is verified-bound to their dashboard account to that account's
//! 主要 AI 員工 (1:1 chats only), after the bind link and before the channel
//! default, without overriding an `@` call or a one-shot pick.

use super::*;
use crate::trigger_route::tests::write_agent;
use crate::trigger_route::turn::TurnDecision;
use duduclaw_auth::{AccessLevel, UserDb, UserRole, UserStatus};

/// The Telegram user id of the staff member (their DM chat id is the same).
const TG_USER: &str = "42";
const TG_DM: i64 = 42;

struct Fixture {
    _dir: tempfile::TempDir,
    ctx: Arc<ReplyContext>,
    db: UserDb,
    user_id: String,
}

/// Employees: `dudu` (main, the gateway default), `finance` (the staff
/// member's personal employee, set as their primary), `sales-rep`, and
/// `retired` (archived). The staff member's Telegram identity is bound with
/// `verified`.
async fn fixture(verified: bool) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let agents = dir.path().join("agents");
    write_agent(&agents, "dudu", "嘟嘟總機", "@嘟嘟總機", "main", "");
    write_agent(&agents, "finance", "財務小幫手", "@財務小幫手", "specialist", "");
    write_agent(&agents, "sales-rep", "業務專員", "@sales-rep", "specialist", "");
    write_agent(&agents, "retired", "退休員工", "@退休員工", "specialist", "");
    let retired = agents.join("retired").join("agent.toml");
    let toml = std::fs::read_to_string(&retired).unwrap();
    std::fs::write(&retired, toml.replace("status = \"active\"", "status = \"archived\"")).unwrap();
    std::fs::write(
        dir.path().join("config.toml"),
        "[general]\ndefault_agent = \"dudu\"\n",
    )
    .unwrap();
    let mut registry = duduclaw_agent::AgentRegistry::new(agents);
    registry.scan().await.unwrap();
    assert!(
        registry
            .get("retired")
            .is_some_and(|a| !a.config.agent.status.is_operational()),
        "the archived employee keeps its registry entry"
    );
    let sessions =
        Arc::new(crate::session::SessionManager::new(&dir.path().join("sessions.db")).unwrap());
    let (event_tx, _) = tokio::sync::broadcast::channel(16);
    let status = Arc::new(tokio::sync::RwLock::new(std::collections::HashMap::new()));
    let ctx = Arc::new(ReplyContext::new(
        Arc::new(tokio::sync::RwLock::new(registry)),
        dir.path().to_path_buf(),
        sessions,
        status,
        event_tx,
    ));
    let db = UserDb::new(&dir.path().join("users.db")).unwrap();
    let user = db
        .create_user("staff@rm172.test", "Staff", "StaffPass-12345", UserRole::Employee)
        .unwrap();
    db.bind_agent(&user.id, "finance", AccessLevel::Owner).unwrap();
    db.set_primary_agent(&user.id, Some("finance")).unwrap();
    db.bind_channel_identity(&user.id, "telegram", TG_USER, verified)
        .unwrap();
    Fixture {
        _dir: dir,
        ctx,
        db,
        user_id: user.id,
    }
}

fn routed_to(route: SharedRoute) -> Option<String> {
    match route {
        SharedRoute::Bound(agent) | SharedRoute::Primary(agent) => Some(agent),
        SharedRoute::Unbound => None,
        SharedRoute::Guide(_) => Some("<guide>".into()),
    }
}

async fn route(f: &Fixture, private_chat: bool) -> Option<String> {
    routed_to(resolve_shared_route(&f.ctx, TG_USER, private_chat).await)
}

/// The DM's session, with a unique topic so the process-wide one-shot store
/// is never shared with another test.
fn dm_session() -> String {
    format!("telegram:{TG_DM}:{}", uuid::Uuid::new_v4().simple())
}

#[tokio::test]
async fn rm172_verified_user_with_primary_is_routed_to_it() {
    let f = fixture(true).await;
    assert_eq!(route(&f, true).await.as_deref(), Some("finance"));
    // The 1:1 test the call sites use: the DM chat id is the sender's id.
    assert!(is_private_chat_with(TG_DM, TG_USER));
    assert!(!is_private_chat_with(-100_123, TG_USER));
    assert!(!is_private_chat_with(TG_DM, ""));
    assert!(!is_private_chat_with(TG_DM, "43"));
}

#[tokio::test]
async fn rm142_listed_member_primary_is_refused_without_dashboard_credential() {
    let f = fixture(true).await;
    crate::team_edition::record(f._dir.path(), duduclaw_core::EditionProfile::Enterprise);
    let admin = f.db.create_user("main-admin@test.local", "Admin", "StaffPass-12345", UserRole::Admin).unwrap();
    f.db.bind_agent(&f.user_id, "dudu", AccessLevel::Owner).unwrap();
    f.db.set_primary_agent(&f.user_id, Some("dudu")).unwrap();
    assert_eq!(primary_agent_route(&f.ctx, TG_USER).await, None);
    f.db.set_main_agent_users(&admin.id, &[f.user_id.clone()], true).unwrap();
    assert_eq!(primary_agent_route(&f.ctx, TG_USER).await, None, "unprotected main blocks the list");
    write_agent(&f._dir.path().join("agents"), "dudu", "嘟嘟總機", "@嘟嘟總機", "main",
        "[capabilities]\nallowed_tools = ['Read']\ndenied_tools = ['Bash']\n");
    f.ctx.registry.write().await.scan().await.unwrap();
    assert_eq!(primary_agent_route(&f.ctx, TG_USER).await, None, "unprotected main stays refused");
    {
        let _list = crate::on_behalf_of::access::test_list_in_effect_for(f._dir.path());
        // The list seam does not turn a shared-app identity into a DashboardSession.
        assert!(crate::on_behalf_of::access::main_access_allowed(
            f._dir.path(), &f.user_id, crate::on_behalf_of::access::MainUse::Converse,
        ).unwrap(), "the home-scoped list is effective");
        assert_eq!(primary_agent_route(&f.ctx, TG_USER).await, None,
            "shared-app credentials cannot use the main-person list");
        crate::team_edition::record(f._dir.path(), duduclaw_core::EditionProfile::Personal);
        assert_eq!(primary_agent_route(&f.ctx, TG_USER).await, None);
    }
    // Generic channel routing was never subject to WebChat's main gate.
    let sender = crate::trigger_route::access::for_channel_sender(f._dir.path(), "telegram", TG_USER);
    let reg = f.ctx.registry.read().await;
    assert!(sender.webchat_scope.is_none());
    assert!(sender.may_call(reg.get("dudu").unwrap(), Some("dudu")));
}

#[tokio::test]
async fn rm172_unverified_identity_gets_the_default() {
    let f = fixture(false).await;
    assert_eq!(route(&f, true).await, None, "a claimed identity is not proof");
}

#[tokio::test]
async fn rm172_no_primary_gets_the_default() {
    let f = fixture(true).await;
    f.db.set_primary_agent(&f.user_id, None).unwrap();
    assert_eq!(route(&f, true).await, None);
}

#[tokio::test]
async fn rm172_archived_primary_falls_back_to_the_default() {
    let f = fixture(true).await;
    f.db.bind_agent(&f.user_id, "retired", AccessLevel::Owner).unwrap();
    f.db.set_primary_agent(&f.user_id, Some("retired")).unwrap();
    assert_eq!(route(&f, true).await, None);
}

#[tokio::test]
async fn rm172_account_no_longer_allowed_falls_back_to_the_default() {
    let f = fixture(true).await;
    assert_eq!(route(&f, true).await.as_deref(), Some("finance"));

    // Downgraded to Viewer: WebChat would no longer hand them this employee.
    f.db.bind_agent(&f.user_id, "finance", AccessLevel::Viewer).unwrap();
    assert_eq!(route(&f, true).await, None, "viewer binding");

    // Binding removed entirely.
    f.db.bind_agent(&f.user_id, "finance", AccessLevel::Owner).unwrap();
    assert_eq!(route(&f, true).await.as_deref(), Some("finance"));
    f.db.unbind_agent(&f.user_id, "finance").unwrap();
    assert_eq!(route(&f, true).await, None, "binding removed");

    // Account suspended.
    f.db.bind_agent(&f.user_id, "finance", AccessLevel::Owner).unwrap();
    f.db.set_primary_agent(&f.user_id, Some("finance")).unwrap();
    assert_eq!(route(&f, true).await.as_deref(), Some("finance"));
    f.db.set_user_status(&f.user_id, UserStatus::Suspended).unwrap();
    assert_eq!(route(&f, true).await, None, "suspended account");
}

#[tokio::test]
async fn rm172_primary_follows_the_webchat_target_rules() {
    // A non-admin's primary on the main-role (gateway default) employee is
    // refused by WebChat, so the shared bot does not route there either; the
    // message takes the ordinary default path instead of a refusal.
    let f = fixture(true).await;
    f.db.bind_agent(&f.user_id, "dudu", AccessLevel::Operator).unwrap();
    f.db.set_primary_agent(&f.user_id, Some("dudu")).unwrap();
    assert_eq!(route(&f, true).await, None);
}

#[tokio::test]
async fn rm172_bind_link_beats_the_primary() {
    let f = fixture(true).await;
    let token = f
        .ctx
        .agent_binding
        .generate_bind_token("telegram", "sales-rep", 10, 1)
        .await;
    f.ctx
        .agent_binding
        .redeem_bind_token("telegram", &token, TG_USER)
        .await
        .unwrap();
    assert_eq!(route(&f, true).await.as_deref(), Some("sales-rep"));
}

#[tokio::test]
async fn rm172_mention_and_one_shot_beat_the_primary() {
    let f = fixture(true).await;
    // The staff member may call sales-rep (any binding level).
    f.db.bind_agent(&f.user_id, "sales-rep", AccessLevel::Viewer).unwrap();
    let primary = route(&f, true).await;
    assert_eq!(primary.as_deref(), Some("finance"));
    let session = dm_session();

    // A message that calls nobody stays with the primary (the default).
    let plain = telegram_trigger_decision(
        &f.ctx, &session, TG_USER, "幫我算帳", primary.as_deref(), "rm172-e1", false,
    )
    .await;
    assert_eq!(plain, TurnDecision::Default);

    // `@` another employee: that employee answers this message, labelled.
    let called = telegram_trigger_decision(
        &f.ctx, &session, TG_USER, "@sales-rep 報價", primary.as_deref(), "rm172-e2", false,
    )
    .await;
    assert_eq!(
        called,
        TurnDecision::Agent {
            id: "sales-rep".into(),
            via_trigger: true
        }
    );

    // A one-shot pick from the `@` list wins over the primary for the next
    // message, then routing returns to the primary.
    let ask = telegram_pick(&f.ctx, &session, TG_USER, "sales-rep", true).await;
    assert!(ask.contains("業務專員"), "{ask}");
    let next = telegram_trigger_decision(
        &f.ctx, &session, TG_USER, "這個月的報價", primary.as_deref(), "rm172-e3", true,
    )
    .await;
    assert_eq!(
        next,
        TurnDecision::Agent {
            id: "sales-rep".into(),
            via_trigger: true
        }
    );
    let after = telegram_trigger_decision(
        &f.ctx, &session, TG_USER, "謝謝", primary.as_deref(), "rm172-e4", true,
    )
    .await;
    assert_eq!(after, TurnDecision::Default);
}

#[tokio::test]
async fn rm246_telegram_room_cannot_use_a_private_bind_link() {
    let f = fixture(true).await;
    f.db.bind_agent(&f.user_id, "sales-rep", AccessLevel::Operator).unwrap();
    let conversation = "telegram:-100123:7";
    let (plan, digest) = crate::channel_routes::fixture_plan(&f.ctx.home_dir, "group-route",
        &[("telegram", "test-bot", conversation, TG_USER, &f.user_id, "finance")]);
    crate::channel_routes::apply(&f.ctx.home_dir, &plan, &digest).unwrap();
    let group = crate::channel_routes::admit(&f.ctx, "telegram", "test-bot", conversation, TG_USER).await.unwrap();
    let before = telegram_trigger_decision(&f.ctx, conversation, TG_USER, "@財務小幫手 請處理", Some(group.agent()), "fixture-before", true).await;
    let legacy_group = route(&f, false).await;
    let token = f
        .ctx
        .agent_binding
        .generate_bind_token("telegram", "sales-rep", 10, 1)
        .await;
    f.ctx
        .agent_binding
        .redeem_bind_token("telegram", &token, TG_USER)
        .await
        .unwrap();
    assert_eq!(route(&f, true).await.as_deref(), Some("sales-rep"));
    assert_eq!(route(&f, false).await, legacy_group);
    let group = crate::channel_routes::admit(&f.ctx, "telegram", "test-bot", conversation, TG_USER).await.unwrap();
    let after = telegram_trigger_decision(&f.ctx, conversation, TG_USER, "@財務小幫手 請處理", Some(group.agent()), "fixture-after", true).await;
    assert!(matches!(&before, TurnDecision::Agent { id, .. } if id == "finance"));
    assert_eq!(before, after);
}

#[tokio::test]
async fn rm246_telegram_revoked_or_reassigned_media_never_reaches_download_or_disk() {
    use axum::{Json, Router};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Notify;
    let f = fixture(true).await;
    f.db.bind_agent(&f.user_id, "sales-rep", AccessLevel::Operator).unwrap();
    let (plan, digest) = crate::channel_routes::fixture_plan(&f.ctx.home_dir, "old-media-route",
        &[("telegram", "test-bot", "telegram:42", TG_USER, &f.user_id, "finance")]);
    crate::channel_routes::apply(&f.ctx.home_dir, &plan, &digest).unwrap();
    let held = crate::channel_routes::admit(&f.ctx, "telegram", "test-bot", "telegram:42", TG_USER).await.unwrap();
    let requested = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let downloads = Arc::new(AtomicUsize::new(0));
    let capture = requested.clone();
    let release = resume.clone();
    let counted = downloads.clone();
    let server = Router::new().route("/bot-test/getFile", axum::routing::get(move || {
        let capture = capture.clone();
        let release = release.clone();
        async move {
            capture.notify_one();
            release.notified().await;
            Json(serde_json::json!({"ok":true,"result":{"file_id":"synthetic", "file_path":"fixtures/attachment.txt"}}))
        }
    })).route("/file/bot-test/fixtures/attachment.txt", axum::routing::get(move || {
        let counted = counted.clone();
        async move { counted.fetch_add(1, Ordering::SeqCst); "synthetic" }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/bot-test", listener.local_addr().unwrap());
    let serving = tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
    let client = reqwest::Client::new();
    let (attempt, ()) = tokio::join!(
        download_telegram_file(&client, &base, "synthetic", &f.ctx, &held),
        async {
            tokio::time::timeout(std::time::Duration::from_secs(3), requested.notified()).await.unwrap();
            let (plan, digest) = crate::channel_routes::fixture_plan(&f.ctx.home_dir, "new-media-route",
                &[("telegram", "test-bot", "telegram:42", TG_USER, &f.user_id, "sales-rep")]);
            crate::channel_routes::apply(&f.ctx.home_dir, &plan, &digest).unwrap();
            resume.notify_one();
        },
    );
    assert!(attempt.is_err());
    assert_eq!(downloads.load(Ordering::SeqCst), 0);
    assert!(crate::channel_routes::media_base(&f.ctx, Some(&held)).await.is_none());
    let new = crate::channel_routes::admit(&f.ctx, "telegram", "test-bot", "telegram:42", TG_USER).await.unwrap();
    f.db.unbind_channel_identity("telegram", TG_USER).unwrap();
    assert!(download_telegram_file(&client, &base, "synthetic", &f.ctx, &new).await.is_err());
    assert!(crate::channel_routes::media_base(&f.ctx, Some(&new)).await.is_none());
    assert_eq!(downloads.load(Ordering::SeqCst), 0);
    for id in ["finance", "sales-rep"] { assert!(!f.ctx.home_dir.join("agents").join(id).join("attachments").exists()); }
    serving.abort();
}

#[tokio::test]
async fn rm246_telegram_stale_bind_link_refuses_despite_an_active_member_primary() {
    let f = fixture(true).await;
    assert_eq!(route(&f, true).await.as_deref(), Some("finance"));
    let token = f
        .ctx
        .agent_binding
        .generate_bind_token("telegram", "retired", 10, 1)
        .await;
    f.ctx
        .agent_binding
        .redeem_bind_token("telegram", &token, TG_USER)
        .await
        .unwrap();
    assert!(
        matches!(resolve_shared_route(&f.ctx, TG_USER, true).await, SharedRoute::Guide(text)
        if text == crate::channel_reply::SELECTED_AGENT_UNAVAILABLE)
    );
    assert!(f.ctx.agent_binding.unbind("telegram", TG_USER).await);
    assert_eq!(route(&f, true).await.as_deref(), Some("finance"));
}

#[test]
fn rm246_telegram_unbound_media_stops_at_the_adapter() {
    crate::test_support::run_on_big_stack(
        rm246_telegram_unbound_media_stops_at_the_adapter_body,
        false,
    );
}

async fn rm246_telegram_unbound_media_stops_at_the_adapter_body() {
    let f = fixture(false).await;
    let provider = crate::test_channel_provider::TestChannelProvider::start().await;
    f.ctx
        .channel_settings
        .set("telegram", "global", keys::SHARED_BOT_BINDING, "true")
        .await
        .unwrap();
    let msg = serde_json::from_value(serde_json::json!({
        "message_id": 1,
        "chat": { "id": TG_DM, "type": "private" },
        "from": { "id": TG_DM, "is_bot": false },
        "caption": "synthetic payload",
        "document": { "file_id": "synthetic-document", "file_name": "private.txt" }
    }))
    .unwrap();
    let model_calls = crate::model_call_probe::calls();
    process_telegram_message(
        msg,
        reqwest::Client::new(),
        telegram_poll_api_base(&provider.token),
        provider.token.clone(),
        f.ctx.clone(),
        "fixture".into(),
        None,
        "fixture".into(),
        "fixture".into(),
    )
    .await;
    let requests = provider.requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].path.ends_with("/sendMessage"));
    assert!(requests[0].body["text"].as_str().unwrap().contains("綁定"));
    assert!(
        !requests[0].body["text"]
            .as_str()
            .unwrap()
            .contains("synthetic payload")
    );
    assert_eq!(crate::model_call_probe::calls(), model_calls);
    assert!(
        f.ctx
            .session_manager
            .turn_generation("telegram:42")
            .await
            .unwrap()
            .is_none()
    );
    for dir in [
        "attachments",
        "agents/dudu/attachments",
        "agents/finance/attachments",
    ] {
        assert!(!f._dir.path().join(dir).exists());
    }
}

#[tokio::test]
async fn rm172_shared_bot_binding_mode_routes_a_verified_primary() {
    let f = fixture(true).await;
    f.ctx
        .channel_settings
        .set("telegram", "global", keys::SHARED_BOT_BINDING, "true")
        .await
        .unwrap();
    // Identified staff member: routed, not told to find a bind link.
    assert_eq!(route(&f, true).await.as_deref(), Some("finance"));
    // In a group the mode's guidance is unchanged.
    assert_eq!(route(&f, false).await.as_deref(), Some("<guide>"));
    // Without a usable primary the guidance is unchanged too.
    f.db.set_primary_agent(&f.user_id, None).unwrap();
    assert_eq!(route(&f, true).await.as_deref(), Some("<guide>"));
}

/// The DM conversation the reply-path tests below use (each fixture has its
/// own sessions database, so the plain id is not shared between tests).
fn dm_conversation() -> String {
    format!("telegram:{TG_DM}")
}

const DM_BOT: &str = "test-shared-dm";

fn bind_dm_route(f: &Fixture, agent: &str) {
    let (plan, digest) = crate::channel_routes::fixture_plan(
        &f.ctx.home_dir, &format!("telegram-dm-{agent}"),
        &[("telegram", DM_BOT, &dm_conversation(), TG_USER, &f.user_id, agent)],
    );
    crate::channel_routes::apply(&f.ctx.home_dir, &plan, &digest).unwrap();
}

async fn dm_route_session(f: &Fixture, agent: &str) -> String {
    let route = crate::channel_reply::entry_gate_test_helpers::require_fixture_route(
        &f.ctx, "telegram", DM_BOT, &dm_conversation(), TG_USER, agent,
    )
    .await;
    assert_eq!(route.scoped_takeover_person(), f.user_id);
    route.session_id()
}

/// Send a provider-shaped event through the adapter with the model stubbed.
async fn dm_turn(f: &Fixture, text: &str) -> Vec<crate::test_channel_provider::CapturedRequest> {
    let provider = crate::test_channel_provider::TestChannelProvider::start().await;
    let message = serde_json::from_value(serde_json::json!({
        "message_id": chrono::Utc::now().timestamp_micros(),
        "chat": {"id": TG_DM, "type": "private"},
        "from": {"id": TG_DM, "is_bot": false, "first_name": "Fixture"},
        "text": text,
    })).unwrap();
    process_telegram_message(
        message, reqwest::Client::new(), telegram_poll_api_base(&provider.token),
        provider.token.clone(), f.ctx.clone(), "telegram".into(), None,
        DM_BOT.into(), "fixturebot".into(),
    ).await;
    provider.requests()
}

fn assert_dm_answer(f: &Fixture, agent: &str, session: &str, requests: &[crate::test_channel_provider::CapturedRequest]) {
    let observations = crate::agent_channels::e2e_seam::take_attendance(f._dir.path());
    assert_eq!(observations.len(), 1, "{observations:?}");
    assert_eq!(observations[0].agent, agent);
    assert_eq!(observations[0].session, session);
    assert!(requests.iter().any(|request| request.path.ends_with("/sendMessage")
        && request.body["text"].as_str().is_some_and(|text| text.contains("OWN")
            && !text.contains("CLASH"))), "{requests:?}");
}

/// The employee that owns `session` must be `owner`: claiming it for
/// `other` fails the ownership check.
async fn assert_owned_by(f: &Fixture, session: &str, owner: &str, other: &str) {
    assert_eq!(
        f.ctx.session_manager.session_agent(session).await.unwrap().as_deref(),
        Some(owner),
    );
    assert!(
        f.ctx.session_manager.get_or_create(session, owner).await.is_ok(),
        "{session} belongs to {owner}"
    );
    assert!(
        f.ctx.session_manager.get_or_create(session, other).await.is_err(),
        "{session} is not {other}'s"
    );
}

#[test]
fn rm246_bound_dm_preserves_earlier_default_history_and_clears_only_its_own_history() {
    crate::test_support::run_on_big_stack(
        rm246_bound_dm_preserves_earlier_default_history_and_clears_only_its_own_history_body,
        false,
    );
}

async fn rm246_bound_dm_preserves_earlier_default_history_and_clears_only_its_own_history_body() {
    let f = fixture(true).await;
    bind_dm_route(&f, "finance");
    crate::agent_channels::e2e_seam::arm(f._dir.path());
    let conversation = dm_conversation();
    f.ctx.session_manager.get_or_create(&conversation, "dudu").await.unwrap();
    let bucket = dm_route_session(&f, "finance").await;

    for (text, clear) in [("幫我算帳", "/reset"), ("/ask 幫我算帳", "/new")] {
        let requests = dm_turn(&f, text).await;
        assert_dm_answer(&f, "finance", &bucket, &requests);
        assert!(f.ctx.session_manager.turn_generation(&bucket).await.unwrap().is_some());
        dm_turn(&f, clear).await;
        assert!(f.ctx.session_manager.turn_generation(&bucket).await.unwrap().is_none(), "{clear}");
        assert_owned_by(&f, &conversation, "dudu", "finance").await;
    }

    let requests = dm_turn(&f, "幫我算帳").await;
    assert_dm_answer(&f, "finance", &bucket, &requests);
    let callback = serde_json::from_value(serde_json::json!({
        "id":"fixture-press", "data":"duduclaw:new_session",
        "from":{"id":TG_DM,"is_bot":false},
        "message":{"message_id":7,"chat":{"id":TG_DM,"type":"private"}}
    })).unwrap();
    let provider = crate::test_channel_provider::TestChannelProvider::start().await;
    handle_callback_query(
        &callback, &reqwest::Client::new(), &telegram_poll_api_base(&provider.token),
        &f.ctx, DM_BOT, None,
    ).await;
    assert!(f.ctx.session_manager.turn_generation(&bucket).await.unwrap().is_none());
    assert_owned_by(&f, &conversation, "dudu", "finance").await;
}

#[test]
fn rm246_explicit_dm_route_change_uses_the_new_employee_bucket() {
    crate::test_support::run_on_big_stack(
        rm246_explicit_dm_route_change_uses_the_new_employee_bucket_body,
        false,
    );
}

async fn rm246_explicit_dm_route_change_uses_the_new_employee_bucket_body() {
    let f = fixture(true).await;
    bind_dm_route(&f, "finance");
    crate::agent_channels::e2e_seam::arm(f._dir.path());
    let finance = dm_route_session(&f, "finance").await;

    let requests = dm_turn(&f, "幫我算帳").await;
    assert_dm_answer(&f, "finance", &finance, &requests);
    f.db.bind_agent(&f.user_id, "sales-rep", AccessLevel::Owner).unwrap();
    f.db.set_primary_agent(&f.user_id, Some("sales-rep")).unwrap();

    // A dashboard primary does not change a channel's explicit route.
    let requests = dm_turn(&f, "再一個問題").await;
    assert_dm_answer(&f, "finance", &finance, &requests);
    bind_dm_route(&f, "sales-rep");
    let sales = dm_route_session(&f, "sales-rep").await;
    assert_ne!(finance, sales);
    let requests = dm_turn(&f, "這個月的報價").await;
    assert_dm_answer(&f, "sales-rep", &sales, &requests);
    assert_owned_by(&f, &finance, "finance", "sales-rep").await;
}

#[test]
fn rm246_revoked_dm_route_never_falls_back_to_the_default_employee() {
    crate::test_support::run_on_big_stack(
        rm246_revoked_dm_route_never_falls_back_to_the_default_employee_body,
        false,
    );
}

async fn rm246_revoked_dm_route_never_falls_back_to_the_default_employee_body() {
    let f = fixture(true).await;
    bind_dm_route(&f, "finance");
    crate::agent_channels::e2e_seam::arm(f._dir.path());
    let conversation = dm_conversation();
    let finance = dm_route_session(&f, "finance").await;
    let requests = dm_turn(&f, "幫我算帳").await;
    assert_dm_answer(&f, "finance", &finance, &requests);

    f.db.unbind_agent(&f.user_id, "finance").unwrap();
    let requests = dm_turn(&f, "你好").await;
    assert!(crate::agent_channels::e2e_seam::take_attendance(f._dir.path()).is_empty());
    assert!(!requests.iter().any(|request| request.body["text"].as_str()
        .is_some_and(|text| text.contains("OWN") || text.contains("你好"))));
    assert!(f.ctx.session_manager.turn_generation(&conversation).await.unwrap().is_none());
    assert_owned_by(&f, &finance, "finance", "dudu").await;
}

#[tokio::test]
async fn rm172_shared_bot_binding_mode_still_guides_an_unverified_user() {
    let f = fixture(false).await;
    f.ctx
        .channel_settings
        .set("telegram", "global", keys::SHARED_BOT_BINDING, "true")
        .await
        .unwrap();
    assert_eq!(route(&f, true).await.as_deref(), Some("<guide>"));
}

#[tokio::test]
async fn rm212_shared_bot_uses_avatar_and_rechecks_its_binding() {
    let f = fixture(true).await;
    let admin = f.db.create_user("admin@rm212.test", "Admin", "password123", UserRole::Admin).unwrap();
    f.db.bind_agent(&f.user_id, "sales-rep", AccessLevel::Operator).unwrap();
    f.db.set_avatar_as(&admin.id, &f.user_id, Some("sales-rep")).unwrap();
    assert_eq!(route(&f, true).await.as_deref(), Some("sales-rep"));
    assert_eq!(route(&f, false).await, None, "groups retain their existing route");
    f.db.unbind_agent(&f.user_id, "sales-rep").unwrap();
    assert_eq!(route(&f, true).await, None, "an invalid avatar cannot route to another employee");
    f.db.set_avatar_as(&admin.id, &f.user_id, None).unwrap();
    f.db.set_primary_agent(&f.user_id, Some("finance")).unwrap();
    assert_eq!(route(&f, true).await.as_deref(), Some("finance"));
}

const MENTION_GROUP: i64 = -100_420_062;
const MENTION_BOT: &str = "fixture-shared-group";
const EMPLOYEE_TASK: &str = "請 @財務小幫手 整理帳目";

async fn mention_group_fixture(f: &Fixture) {
    f.ctx
        .channel_settings
        .set(
            "telegram",
            &MENTION_GROUP.to_string(),
            keys::MENTION_ONLY,
            "true",
        )
        .await
        .unwrap();
    crate::group_context::set(
        &f.ctx.home_dir,
        &crate::group_context::GroupConfig {
            channel: "telegram".into(),
            scope_id: "global".into(),
            group_id: MENTION_GROUP.to_string(),
            max_messages: 30,
            max_age_hours: 24,
        },
    )
    .unwrap();
}

fn bind_mention_topic(f: &Fixture, topic: i64) -> String {
    let conversation = telegram_gate_session(MENTION_GROUP, Some(topic));
    let (plan, digest) = crate::channel_routes::fixture_plan(
        &f.ctx.home_dir,
        "telegram-group-employee-mention",
        &[(
            "telegram",
            MENTION_BOT,
            &conversation,
            TG_USER,
            &f.user_id,
            "finance",
        )],
    );
    crate::channel_routes::apply(&f.ctx.home_dir, &plan, &digest).unwrap();
    conversation
}

fn mention_group_message(topic: i64, id: i64, body: serde_json::Value) -> TgMessage {
    let mut event = serde_json::json!({
        "message_id": id,
        "chat": {"id": MENTION_GROUP, "type": "supergroup"},
        "message_thread_id": topic,
        "from": {"id": TG_DM, "is_bot": false, "first_name": "Fixture"},
    });
    event
        .as_object_mut()
        .unwrap()
        .extend(body.as_object().unwrap().clone());
    serde_json::from_value(event).unwrap()
}

async fn mention_group_turn(
    f: &Fixture,
    provider: &crate::test_channel_provider::TestChannelProvider,
    msg: TgMessage,
    account: &str,
    route: Option<crate::channel_routes::InboundRoute>,
) {
    // Match the polling receiver: forward its verified account and admission
    // via the task-local, then enter the real worker handler.
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        crate::channel_routes::scope(
            route,
            process_telegram_message(
                msg,
                reqwest::Client::new(),
                telegram_poll_api_base(&provider.token),
                provider.token.clone(),
                f.ctx.clone(),
                "telegram".into(),
                None,
                account.to_owned(),
                "fixturebot".into(),
            ),
        ),
    )
    .await
    .expect("Telegram fixture must finish");
}

#[test]
fn rm246_telegram_mention_group_runs_bound_employee_and_keeps_native_addresses() {
    crate::test_support::run_on_big_stack(
        rm246_telegram_mention_group_runs_bound_employee_and_keeps_native_addresses_body,
        false,
    );
}

async fn rm246_telegram_mention_group_runs_bound_employee_and_keeps_native_addresses_body() {
    let topic = 17;
    let f = fixture(true).await;
    mention_group_fixture(&f).await;
    let conversation = bind_mention_topic(&f, topic);
    let local_session = crate::channel_reply::entry_gate_test_helpers::require_fixture_route(
        &f.ctx, "telegram", MENTION_BOT, &conversation, TG_USER, "finance",
    )
    .await
    .session_id();
    crate::agent_channels::e2e_seam::arm(&f.ctx.home_dir);
    let pending =
        crate::trigger_route::pending::PendingKey::new("telegram", &conversation, TG_USER);
    use crate::trigger_route::pending::{arm, cancel, next_seq, peek};
    arm(&pending, "sales-rep", "fixture-old-pick", next_seq());

    for (id, body) in [
        (50, serde_json::json!({"text": EMPLOYEE_TASK})),
        (
            51,
            serde_json::json!({
                "text": "@fixturebot 整理帳目",
                "entities": [{"type": "mention", "offset": 0, "length": 11}]
            }),
        ),
        (
            52,
            serde_json::json!({
                "text": "請接著整理帳目",
                "reply_to_message": {
                    "message_id": 49, "chat": {"id": MENTION_GROUP, "type": "supergroup"},
                    "from": {"id": 9, "is_bot": true, "username": "fixturebot"},
                    "text": "上一則 bot 回覆"
                }
            }),
        ),
    ] {
        let provider = crate::test_channel_provider::TestChannelProvider::start().await;
        let msg = mention_group_message(topic, id, body);
        let route = telegram_admission(&f.ctx, &msg, MENTION_BOT, None)
            .await
            .unwrap();
        assert!(route.matches("telegram", MENTION_BOT, &conversation, TG_USER));
        assert!(route.current(&f.ctx).await);
        assert_eq!(route.agent(), "finance");
        assert_eq!(route.session_id(), local_session);
        mention_group_turn(&f, &provider, msg, MENTION_BOT, Some(route)).await;
        let requests = provider.requests();
        let answers: Vec<_> = requests
            .iter()
            .filter(|request| request.path.ends_with("/sendMessage"))
            .collect();
        assert_eq!(answers.len(), 1, "{requests:?}");
        assert_eq!(
            answers[0].body["chat_id"].as_str(),
            Some(MENTION_GROUP.to_string().as_str())
        );
        assert_eq!(answers[0].body["message_thread_id"].as_i64(), Some(topic));
        assert_dm_answer(&f, "finance", &local_session, &requests);
        if id == 50 {
            assert_eq!(peek(&pending, next_seq()).as_deref(), Some("sales-rep"));
            cancel(&pending, "fixture-pick-cleanup", next_seq());
        }
    }

    let sessions = f.ctx.session_manager.list_sessions(None, 10).await.unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, local_session);
    assert_owned_by(&f, &local_session, "finance", "dudu").await;
}

#[test]
fn rm246_telegram_mention_group_refuses_unaddressed_or_out_of_scope_work() {
    crate::test_support::run_on_big_stack(
        rm246_telegram_mention_group_refuses_unaddressed_or_out_of_scope_work_body,
        false,
    );
}

async fn rm246_telegram_mention_group_refuses_unaddressed_or_out_of_scope_work_body() {
    let topic = 20;
    let f = fixture(true).await;
    mention_group_fixture(&f).await;
    let provider = crate::test_channel_provider::TestChannelProvider::start().await;
    crate::agent_channels::e2e_seam::arm(&f.ctx.home_dir);
    let other =
        f.db.create_user(
            "second@rm246.test",
            "Second",
            "StaffPass-12345",
            UserRole::Employee,
        )
        .unwrap();
    f.db.bind_agent(&other.id, "finance", AccessLevel::Operator)
        .unwrap();
    f.db.bind_channel_identity(&other.id, "telegram", "43", true)
        .unwrap();
    f.db.bind_agent(&f.user_id, "sales-rep", AccessLevel::Operator)
        .unwrap();
    write_agent(
        &f.ctx.home_dir.join("agents"),
        "sales-rep",
        "業務專員",
        "@sales-rep",
        "specialist",
        "\n[channels]\npublic_trigger = true\n",
    );
    f.ctx.registry.write().await.scan().await.unwrap();
    assert!(crate::trigger_route::access::is_public_trigger(
        f.ctx.registry.read().await.get("sales-rep").unwrap()
    ));

    let calls_before = crate::model_call_probe::calls();
    let no_route = mention_group_message(topic, 60, serde_json::json!({"text": EMPLOYEE_TASK}));
    assert!(
        telegram_admission(&f.ctx, &no_route, MENTION_BOT, None)
            .await
            .is_none()
    );
    mention_group_turn(&f, &provider, no_route, MENTION_BOT, None).await;

    let conversation = bind_mention_topic(&f, topic);
    let pending =
        crate::trigger_route::pending::PendingKey::new("telegram", &conversation, TG_USER);
    use crate::trigger_route::pending::{arm, cancel, next_seq, peek};
    arm(&pending, "finance", "fixture-old-pick", next_seq());
    for (id, account, admitted, body) in [
        (
            61,
            MENTION_BOT,
            true,
            serde_json::json!({"text": "請整理帳目"}),
        ),
        (
            62,
            MENTION_BOT,
            true,
            serde_json::json!({"text": "@sales-rep 整理帳目"}),
        ),
        (
            63,
            "fixture-other-bot",
            false,
            serde_json::json!({"text": EMPLOYEE_TASK}),
        ),
        (
            64,
            MENTION_BOT,
            false,
            serde_json::json!({
                "text": EMPLOYEE_TASK, "from": {"id": 43, "is_bot": false}
            }),
        ),
        (
            65,
            MENTION_BOT,
            false,
            serde_json::json!({
                "text": EMPLOYEE_TASK, "message_thread_id": topic + 1
            }),
        ),
        (
            66,
            MENTION_BOT,
            true,
            serde_json::json!({
                "text": "請參考一下",
                "reply_to_message": {
                    "message_id": 49, "chat": {"id": MENTION_GROUP, "type": "supergroup"},
                    "from": {"id": 43, "is_bot": false}, "text": EMPLOYEE_TASK
                }
            }),
        ),
        (
            67,
            MENTION_BOT,
            true,
            serde_json::json!({
                "text": "@財務小幫手 整理帳目",
                "entities": [{"type": "blockquote", "offset": 0, "length": 6}]
            }),
        ),
        (
            68,
            MENTION_BOT,
            true,
            serde_json::json!({
                "text": "@finance 請整理帳目",
                "entities": [{"type": "mention", "offset": 0, "length": 8}]
            }),
        ),
        (
            69,
            MENTION_BOT,
            true,
            serde_json::json!({
                "caption": "請整理附檔",
                "document": {"file_id": "synthetic", "file_name": "fixture.txt"}
            }),
        ),
        (
            70,
            MENTION_BOT,
            true,
            serde_json::json!({"text": "@財務小幫手"}),
        ),
        (
            71,
            MENTION_BOT,
            true,
            serde_json::json!({"text": "@業務專員 再請 @財務小幫手 整理帳目"}),
        ),
        (72, MENTION_BOT, true, serde_json::json!({"text": "@財務"})),
        (
            73,
            MENTION_BOT,
            false,
            serde_json::json!({
                "text": EMPLOYEE_TASK,
                "forward_origin": {"type": "hidden_user", "sender_user_name": "Fixture"}
            }),
        ),
    ] {
        let msg = mention_group_message(topic, id, body);
        let route = telegram_admission(&f.ctx, &msg, account, None).await;
        assert_eq!(route.is_some(), admitted, "message {id}");
        if let Some(route) = route.as_ref() {
            assert_eq!(route.agent(), "finance");
            assert!(route.current(&f.ctx).await);
        }
        mention_group_turn(&f, &provider, msg, account, route).await;
        assert!(provider.requests().is_empty(), "message {id}");
    }
    assert_eq!(peek(&pending, next_seq()).as_deref(), Some("finance"));
    cancel(&pending, "fixture-pick-cleanup", next_seq());

    // Admission was valid at queue entry, then direct employee access was revoked.
    let revoked = mention_group_message(topic, 74, serde_json::json!({"text": EMPLOYEE_TASK}));
    let lease = telegram_admission(&f.ctx, &revoked, MENTION_BOT, None)
        .await
        .unwrap();
    f.db.unbind_agent(&f.user_id, "finance").unwrap();
    assert!(!lease.current(&f.ctx).await);
    mention_group_turn(&f, &provider, revoked, MENTION_BOT, Some(lease)).await;

    assert!(
        provider.requests().is_empty(),
        "no media, status, or reply is sent"
    );
    assert_eq!(crate::model_call_probe::calls(), calls_before);
    assert!(crate::agent_channels::e2e_seam::take_attendance(&f.ctx.home_dir).is_empty());
    assert!(
        f.ctx
            .session_manager
            .list_sessions(None, 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(!f.ctx.home_dir.join("group_context.db").exists());
    for path in [
        "attachments",
        "agents/dudu/attachments",
        "agents/finance/attachments",
        "agents/sales-rep/attachments",
    ] {
        assert!(!f.ctx.home_dir.join(path).exists(), "{path}");
    }
}

#[test]
fn rm246_telegram_mention_group_rechecks_route_before_sending_answer() {
    crate::test_support::run_on_big_stack(
        rm246_telegram_mention_group_rechecks_route_before_sending_answer_body,
        false,
    );
}

async fn rm246_telegram_mention_group_rechecks_route_before_sending_answer_body() {
    let topic = 23;
    let f = fixture(true).await;
    mention_group_fixture(&f).await;
    let conversation = bind_mention_topic(&f, topic);
    let provider = crate::test_channel_provider::TestChannelProvider::start().await;
    let mut probe = crate::agent_channels::e2e_seam::arm_waiting(&f.ctx.home_dir);
    let msg = mention_group_message(topic, 80, serde_json::json!({"text": EMPLOYEE_TASK}));
    let route = telegram_admission(&f.ctx, &msg, MENTION_BOT, None)
        .await
        .unwrap();
    assert!(route.current(&f.ctx).await);
    assert!(route.matches("telegram", MENTION_BOT, &conversation, TG_USER));
    let session = route.open_turn_session(&f.ctx, &conversation).await.unwrap();

    let turn = mention_group_turn(&f, &provider, msg, MENTION_BOT, Some(route.clone()));
    let revoke = async {
        let entered = tokio::time::timeout(std::time::Duration::from_secs(5), probe.entered.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(entered.session_id, session.id);
        f.db.unbind_agent(&f.user_id, "finance").unwrap();
        assert!(!route.current(&f.ctx).await);
        entered.release.send(()).unwrap();
    };
    tokio::join!(turn, revoke);

    assert!(
        !provider
            .requests()
            .iter()
            .any(|request| request.path.ends_with("/sendMessage")
                || request.path.ends_with("/sendDocument")
                || request.path.ends_with("/sendAudio"))
    );
}

#[test]
fn rm246_telegram_mention_group_rejects_ambiguous_employee_name_after_utf16_entity() {
    crate::test_support::run_on_big_stack(
        rm246_telegram_mention_group_rejects_ambiguous_employee_name_after_utf16_entity_body,
        false,
    );
}

async fn rm246_telegram_mention_group_rejects_ambiguous_employee_name_after_utf16_entity_body() {
    use duduclaw_agent::trigger_match::{MentionScan, scan_mentions};

    let f = fixture(true).await;
    let agents = f.ctx.home_dir.join("agents");
    for (id, trigger) in [("finance", "@financedesk"), ("sales-rep", "@salesdesk")] {
        write_agent(&agents, id, "財務輪值", trigger, "specialist", "");
    }
    f.ctx.registry.write().await.scan().await.unwrap();
    assert_eq!(
        f.db.check_agent_access(&f.user_id, "sales-rep").unwrap(),
        None,
        "the verified member can only operate one of the two employees"
    );

    let topic = 26;
    mention_group_fixture(&f).await;
    let conversation = bind_mention_topic(&f, topic);
    let prefix = "🧾 請 ";
    let person = "@fixturemember";
    let task = " 轉給 @財務輪值 整理帳目";
    let msg = mention_group_message(
        topic,
        90,
        serde_json::json!({
            "text": format!("{prefix}{person}{task}"),
            "entities": [{
                "type": "mention",
                "offset": prefix.encode_utf16().count(),
                "length": person.encode_utf16().count(),
            }],
        }),
    );
    let route = telegram_admission(&f.ctx, &msg, MENTION_BOT, None)
        .await
        .unwrap();
    assert!(route.matches("telegram", MENTION_BOT, &conversation, TG_USER));
    assert_eq!(route.agent(), "finance");
    assert!(route.current(&f.ctx).await);

    let authored = telegram_employee_text(&msg, "fixturebot", true).unwrap();
    assert_eq!(
        authored,
        format!("{prefix}{}{task}", " ".repeat(person.len()))
    );
    {
        let registry = f.ctx.registry.read().await;
        let targets = crate::trigger_route::mention_targets(&registry);
        let MentionScan::Partial { candidates, .. } = scan_mentions(&authored, &targets, &|_| true)
        else {
            panic!("the normalised name must be ambiguous");
        };
        assert_eq!(
            candidates
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>(),
            std::collections::BTreeSet::from(["finance".to_owned(), "sales-rep".to_owned()])
        );
    }

    let provider = crate::test_channel_provider::TestChannelProvider::start().await;
    let probe = crate::agent_channels::e2e_seam::arm_waiting(&f.ctx.home_dir);
    let calls_before = crate::model_call_probe::calls();
    mention_group_turn(&f, &provider, msg, MENTION_BOT, Some(route)).await;
    assert_eq!(crate::model_call_probe::calls(), calls_before);
    assert!(crate::agent_channels::e2e_seam::take_attendance(&f.ctx.home_dir).is_empty());
    assert!(provider.requests().is_empty());
    assert!(
        f.ctx
            .session_manager
            .list_sessions(None, 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(!f.ctx.home_dir.join("group_context.db").exists());
    for path in [
        "attachments",
        "agents/finance/attachments",
        "agents/sales-rep/attachments",
    ] {
        assert!(!f.ctx.home_dir.join(path).exists(), "{path}");
    }
    drop(probe);
}
