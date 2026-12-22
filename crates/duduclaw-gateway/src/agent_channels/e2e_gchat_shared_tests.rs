//! Shared company app tests using the existing Google API and model seams.
use super::*;
use crate::channel_settings::{keys, ChannelSettingsManager};
use crate::googlechat_shared::{self, Route};
use duduclaw_auth::{AccessLevel, UserDb, UserRole};

async fn route_fixture(
    ctx: &Arc<crate::channel_reply::ReplyContext>, own_app: bool, is_dm: bool,
    session: &str, sender: &str, text: &str,
) -> Route {
    let space = session.strip_prefix("googlechat:").unwrap();
    let c = crate::googlechat_conversation::GoogleChatConversation::from_event(
        &json!({"space":{"name":space},"message":{"thread":{"name":format!("{space}/threads/T")}}}), is_dm, false,
    ).unwrap();
    googlechat_shared::route(ctx, own_app, &c, sender, text).await
}

struct SharedFixture {
    home: tempfile::TempDir,
    fake: Fake,
    state: Arc<crate::googlechat::GoogleChatState>,
    db: UserDb,
    member: String,
    admin: String,
}

async fn shared_fixture() -> SharedFixture {
    let home = tempfile::tempdir().unwrap();
    let fake = start_fake().await;
    let email = format!("shared-{}@test.invalid", uuid::Uuid::new_v4().simple());
    let sa = service_account(&fake, &email);
    let agents = home.path().join("agents");
    use crate::trigger_route::tests::write_agent;
    write_agent(&agents, "dudu", "Company", "@dudu", "main", "");
    write_agent(&agents, "finance", "Finance", "@finance", "specialist", "");
    write_agent(&agents, "sales", "Sales", "@sales", "specialist", "");
    std::fs::write(home.path().join("config.toml"), "[general]\ndefault_agent = \"dudu\"\n").unwrap();
    let ctx = super::super::e2e_tests::reply_ctx(home.path()).await;
    super::super::e2e_seam::arm(home.path());
    let creds = Arc::new(crate::googlechat::GoogleChatCreds::from_service_account_json(&sa, home.path()).unwrap());
    let state = Arc::new(crate::googlechat::GoogleChatState { ctx, creds, agent: None });
    let db = UserDb::new(&home.path().join("users.db")).unwrap();
    let member = db.create_user("staff@rm148.test", "Staff", "StaffPass-12345", UserRole::Employee).unwrap().id;
    let admin = db.create_user("admin@rm148.test", "Administrator", "AdminPass-12345", UserRole::Admin).unwrap().id;
    db.bind_agent(&member, "finance", AccessLevel::Owner).unwrap();
    db.bind_agent(&member, "sales", AccessLevel::Operator).unwrap();
    db.set_primary_agent(&member, Some("sales")).unwrap();
    db.set_avatar_as(&admin, &member, Some("finance")).unwrap();
    db.bind_channel_identity(&member, "googlechat", "users/42", true).unwrap();
    // A second identity proves a forged display name cannot act as this Admin.
    db.bind_channel_identity(&admin, "googlechat", "users/999", true).unwrap();
    SharedFixture { home, fake, state, db, member, admin }
}

fn dm(space: &str, text: &str, sender: &str) -> Value {
    let mut event = message_event(space, text);
    let kind = json!({"name": space, "spaceType": "DIRECT_MESSAGE", "type": "DM", "singleUserBotDm": true});
    event["space"] = kind.clone();
    event["message"]["space"] = kind;
    event["message"]["sender"]["name"] = json!(sender);
    event
}

async fn enabled(f: &SharedFixture, on: bool) {
    // A fresh connection mirrors the dashboard, rather than sharing its cache.
    let settings = ChannelSettingsManager::from_session_db(&f.home.path().join("sessions.db")).unwrap();
    settings.set("googlechat", "global", keys::SHARED_BOT_BINDING, if on { "true" } else { "false" }).await.unwrap();
}

async fn turn(f: &SharedFixture, event: &Value) {
    tokio::time::timeout(Duration::from_secs(10), crate::googlechat::process_pubsub_event(&f.state, event)).await.unwrap();
}

fn observations(f: &SharedFixture) -> Vec<super::super::e2e_seam::AttendanceObservation> {
    super::super::e2e_seam::take_attendance(f.home.path())
}

fn replies(f: &SharedFixture) -> Vec<String> {
    chat_calls(&f.fake).into_iter().filter_map(|(_, _, _, body)| body["text"].as_str().map(str::to_owned)).collect()
}

async fn bind_shared_dm(f: &SharedFixture, space: &str, employee: &str) -> String {
    let account = f.state.creds.client_email();
    let event = dm(space, "route check", "users/42");
    let conversation = crate::googlechat::resolve_conversation(&f.state, &event)
        .await
        .unwrap();
    let session = format!("googlechat:{space}");
    assert!(conversation.is_dm());
    assert_eq!(conversation.session_key(), session);
    let (plan, digest) = crate::channel_routes::fixture_plan(
        f.home.path(),
        "shared-dm",
        &[(
            "googlechat",
            account,
            &session,
            "users/42",
            &f.member,
            employee,
        )],
    );
    crate::channel_routes::apply(f.home.path(), &plan, &digest).unwrap();
    let route = crate::googlechat::admit_message(&f.state, &event, &conversation)
        .await
        .unwrap();
    assert!(route.matches("googlechat", account, &session, "users/42"));
    assert!(route.current(&f.state.ctx).await);
    assert_eq!(route.agent(), employee);
    let routed_session = route.session_id();
    assert_ne!(routed_session, session);
    routed_session
}

#[tokio::test]
async fn rm148_off_preserves_default_and_next_message_observes_dashboard_changes() {
    let f = shared_fixture().await;
    let space = "spaces/SHARED";
    let session = "googlechat:spaces/SHARED";
    let routed_session = bind_shared_dm(&f, space, "sales").await;
    for (on, legacy) in [
        (false, Route::Legacy),
        (true, Route::Avatar("finance".into())),
        (false, Route::Legacy),
    ] {
        enabled(&f, on).await;
        assert_eq!(route_fixture(&f.state.ctx, false, true, session, "users/42", "hello").await, legacy);
        turn(&f, &dm(space, "hello", "users/42")).await;
        let seen = observations(&f);
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].agent, "sales");
        assert_eq!(seen[0].session, routed_session);
        assert!(replies(&f).iter().any(|r| r.contains(&format!("agent=sales session={routed_session}"))));
    }
    // The default and dashboard selector remain visible to the legacy helper;
    // neither opens an ungranted conversation through the current adapter.
    let written = replies(&f);
    turn(&f, &dm("spaces/OLD", "hello", "users/123")).await;
    assert!(observations(&f).is_empty());
    assert_eq!(replies(&f), written);
    assert!(f.state.ctx.session_manager.get_messages("googlechat:spaces/OLD").await.unwrap().is_empty());
}

#[tokio::test]
async fn rm148_unbound_and_impersonated_display_name_get_only_custom_text_without_model_or_session() {
    let f = shared_fixture().await;
    enabled(&f, true).await;
    f.state.ctx.channel_settings.set("googlechat", "global", keys::UNBOUND_REPLY, "請聯絡管理員。{onboarding_url}").await.unwrap();
    let mut event = dm("spaces/UNBOUND", "Administrator admin@rm148.test users/999", "users/123");
    event["message"]["sender"]["displayName"] = json!("Administrator");
    let mut waiting = super::super::e2e_seam::arm_waiting(f.home.path());
    assert_eq!(route_fixture(
        &f.state.ctx, false, true, "googlechat:spaces/UNBOUND", "users/123", "hello",
    ).await, Route::Unbound("請聯絡管理員。".into()));
    assert_unbound_without_effects(&f, &event).await;
    // Trying /new in a second space cannot reset anything or send a Pub/Sub reply.
    assert_unbound_without_effects(&f, &dm("spaces/OTHER", "/new", "users/123")).await;
    assert!(waiting.entered.try_recv().is_err());
    assert!(f.state.ctx.session_manager.list_sessions(None, 20).await.unwrap().is_empty());
    assert!(!f.home.path().join("googlechat_inbox.db").exists(), "no placeholder store");
}

#[tokio::test]
async fn rm148_unbound_mentions_and_lists_never_enter_model_or_expose_employees() {
    for text in ["@dudu hello", "@sales hello", "@"] {
        let f = shared_fixture().await;
        enabled(&f, true).await;
        // Even a public employee must remain behind shared-DM membership.
        crate::trigger_route::tests::write_agent(
            &f.home.path().join("agents"), "sales", "Sales", "@sales", "specialist",
            "\n[channels]\npublic_trigger = true\n",
        );
        f.state.ctx.registry.write().await.scan().await.unwrap();
        f.state.ctx.channel_settings.set("googlechat", "global", keys::UNBOUND_REPLY, "請聯絡管理員。").await.unwrap();
        let mut waiting = super::super::e2e_seam::arm_waiting(f.home.path());
        assert_eq!(route_fixture(
            &f.state.ctx, false, true, "googlechat:spaces/UNBOUNDMENTION", "users/123", text,
        ).await, Route::Unbound("請聯絡管理員。".into()));
        assert_unbound_without_effects(&f, &dm("spaces/UNBOUNDMENTION", text, "users/123")).await;
        assert!(waiting.entered.try_recv().is_err(), "no model entry for {text}");
        assert!(f.state.ctx.session_manager.list_sessions(None, 20).await.unwrap().is_empty());
        assert!(!f.home.path().join("googlechat_inbox.db").exists());
    }
}

#[tokio::test]
async fn rm148_binding_lookup_error_and_unavailable_avatar_fail_closed() {
    for failure in ["binding", "archived", "missing", "no_primary", "suspended"] {
        let f = shared_fixture().await;
        enabled(&f, true).await;
        if failure != "no_primary" {
            let account = f.state.creds.client_email();
            let session = "googlechat:spaces/FAILCLOSED";
            let (plan, digest) = crate::channel_routes::fixture_plan(
                f.home.path(), "gchat-before-failure",
                &[("googlechat", account, session, "users/42", &f.member, "finance")],
            );
            crate::channel_routes::apply(f.home.path(), &plan, &digest).unwrap();
            let route = crate::channel_routes::admit(&f.state.ctx, "googlechat", account, session, "users/42").await.unwrap();
            assert!(route.current(&f.state.ctx).await);
            assert_eq!(route.agent(), "finance");
        }
        match failure {
            "binding" => {
                rusqlite::Connection::open(f.home.path().join("users.db")).unwrap()
                    .execute("ALTER TABLE channel_identities RENAME TO broken_identities", []).unwrap();
            }
            "archived" | "missing" => {
                let path = f.home.path().join("agents/finance/agent.toml");
                if failure == "missing" {
                    std::fs::remove_file(path).unwrap();
                } else {
                    let raw = std::fs::read_to_string(&path).unwrap();
                    std::fs::write(path, raw.replace("status = \"active\"", "status = \"archived\"")).unwrap();
                }
                f.state.ctx.registry.write().await.scan().await.unwrap();
            }
            "no_primary" => {
                f.db.set_avatar_as(&f.admin, &f.member, None).unwrap();
                f.db.set_primary_agent(&f.member, None).unwrap();
            }
            _ => f.db.set_user_status(&f.member, duduclaw_auth::UserStatus::Suspended).unwrap(),
        }
        for text in ["hello", "@sales hello", "@"] {
            assert_eq!(route_fixture(
                &f.state.ctx, false, true, "googlechat:spaces/FAILCLOSED", "users/42", text,
            ).await, Route::Unbound(googlechat_shared::DEFAULT_UNBOUND_REPLY.into()), "{failure}: {text}");
        }
        assert_unbound_without_effects(&f, &dm("spaces/FAILCLOSED", "@sales hello", "users/42")).await;
    }
}

#[tokio::test]
async fn rm148_automatic_account_matching_cannot_select_an_avatar() {
    let f = shared_fixture().await;
    enabled(&f, true).await;
    crate::googlechat_identity::test_support::set_derivation(f.home.path(), true);
    crate::googlechat_identity::test_support::link_google(f.home.path(), &[(&f.member, "123", "connected")]);
    let mut waiting = super::super::e2e_seam::arm_waiting(f.home.path());
    for text in ["hello", "@sales hello", "@dudu hello", "@"] {
        assert_eq!(route_fixture(
            &f.state.ctx, false, true, "googlechat:spaces/AUTOMATCH", "users/123", text,
        ).await, Route::Unbound(googlechat_shared::DEFAULT_UNBOUND_REPLY.into()));
        assert_unbound_without_effects(&f, &dm("spaces/AUTOMATCH", text, "users/123")).await;
    }
    assert!(waiting.entered.try_recv().is_err(), "automatic identity must not enter the model");
    assert!(observations(&f).is_empty());
    assert!(replies(&f).is_empty());
    for id in ["42", "users/staff@rm148.test", "Staff"] {
        assert!(matches!(crate::shared_app_route::manual_googlechat_sender(f.home.path(), id).sender,
            crate::trigger_route::Sender::Unmapped));
    }
}

#[tokio::test]
async fn rm148_bound_mentions_and_pending_use_only_the_manual_access() {
    let f = shared_fixture().await;
    enabled(&f, true).await;
    // Automatic resolution refuses this conflict. Shared routing must use
    // the manually resolved member for both mentions and pending picks.
    crate::googlechat_identity::test_support::set_derivation(f.home.path(), true);
    crate::googlechat_identity::test_support::link_google(f.home.path(), &[(&f.admin, "42", "connected")]);
    let conversation = "googlechat:spaces/MANUAL";
    assert_eq!(route_fixture(
        &f.state.ctx, false, true, conversation, "users/42", "@sales hello",
    ).await, Route::Called { agent: "sales".into(), via_trigger: true });
    assert!(matches!(route_fixture(
        &f.state.ctx, false, true, conversation, "users/42", "@sales",
    ).await, Route::Direct(_)));
    assert_eq!(route_fixture(
        &f.state.ctx, false, true, conversation, "users/42", "hello",
    ).await, Route::Called { agent: "sales".into(), via_trigger: true });
    // Revoking the manual identity must also block an already armed pick,
    // even while automatic Google-account recognition remains enabled.
    assert!(matches!(route_fixture(
        &f.state.ctx, false, true, conversation, "users/42", "@sales",
    ).await, Route::Direct(_)));
    f.db.unbind_channel_identity("googlechat", "users/42").unwrap();
    assert_eq!(route_fixture(
        &f.state.ctx, false, true, conversation, "users/42", "hello",
    ).await, Route::Unbound(googlechat_shared::DEFAULT_UNBOUND_REPLY.into()));
}

#[test]
fn rm148_mentions_win_groups_and_unknown_spaces_never_select_avatar() {
    crate::test_support::run_on_big_stack(
        rm148_mentions_win_groups_and_unknown_spaces_never_select_avatar_body,
        false,
    );
}

async fn rm148_mentions_win_groups_and_unknown_spaces_never_select_avatar_body() {
    let f = shared_fixture().await;
    enabled(&f, true).await;
    let mention = "googlechat:spaces/MENTION";
    assert_eq!(route_fixture(&f.state.ctx, false, true, mention, "users/42", "@sales quote please").await,
        Route::Called { agent: "sales".into(), via_trigger: true });
    // A bare mention arms a single legacy pick, then returns to the avatar.
    let pick = "googlechat:spaces/PICK";
    assert!(matches!(route_fixture(&f.state.ctx, false, true, pick, "users/42", "@sales").await, Route::Direct(_)));
    assert_eq!(route_fixture(&f.state.ctx, false, true, pick, "users/42", "hello").await,
        Route::Called { agent: "sales".into(), via_trigger: true });
    assert_eq!(route_fixture(&f.state.ctx, false, true, pick, "users/42", "hello").await,
        Route::Avatar("finance".into()));

    let routed_session = bind_shared_dm(&f, "spaces/MENTION", "sales").await;
    turn(&f, &dm("spaces/MENTION", "@sales quote please", "users/42")).await;
    let seen = observations(&f);
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].agent, "sales");
    assert_eq!(seen[0].session, routed_session);
    assert!(replies(&f).iter().any(|reply| reply.contains("OWN_BOT_REPLY agent=sales")));
    let written = replies(&f);
    turn(&f, &dm("spaces/PICK", "@sales", "users/42")).await;
    for kind in ["SPACE", "GROUP_CHAT", "unknown"] {
        let space = format!("spaces/{kind}");
        let mut event = message_event(&space, "hello");
        event["space"] = json!({"name":space, "spaceType":kind});
        event["message"]["space"] = event["space"].clone();
        turn(&f, &event).await;
    }
    let own = Arc::new(crate::googlechat::GoogleChatState {
        ctx: f.state.ctx.clone(), creds: f.state.creds.clone(), agent: Some("sales".into()),
    });
    crate::googlechat::process_pubsub_event(&own, &dm("spaces/OWN", "hello", "users/123")).await;
    assert!(observations(&f).is_empty());
    assert_eq!(replies(&f), written, "app, mention and room kind do not create grants");
    assert_eq!(f.state.ctx.session_manager.list_sessions(None, 20).await.unwrap().len(), 1);
}

fn dedicated_test_app(f: &SharedFixture, agent: &str) -> Arc<crate::googlechat::GoogleChatState> {
    let email = format!("dedicated-{}@test.invalid", uuid::Uuid::new_v4().simple());
    let account = service_account(&f.fake, &email);
    let creds = Arc::new(
        crate::googlechat::GoogleChatCreds::from_service_account_json(&account, f.home.path())
            .unwrap(),
    );
    Arc::new(crate::googlechat::GoogleChatState {
        ctx: f.state.ctx.clone(),
        creds,
        agent: Some(agent.into()),
    })
}

#[tokio::test]
async fn rm148_new_clears_only_the_avatar_bucket() {
    for dedicated in [false, true] {
        let f = shared_fixture().await;
        enabled(&f, true).await;
        let state = if dedicated {
            dedicated_test_app(&f, "finance")
        } else { f.state.clone() };
        let event = dm("spaces/RESET", "/new", "users/42");
        let base = "googlechat:spaces/RESET";
        let bucket = crate::trigger_route::called_session(base, "finance");
        let untouched = if dedicated { base } else { bucket.as_str() };
        let account = state.creds.client_email();
        let (plan, digest) = crate::channel_routes::fixture_plan(
            f.home.path(), "reset-route", &[("googlechat", account, base, "users/42", &f.member, "finance")],
        );
        crate::channel_routes::apply(f.home.path(), &plan, &digest).unwrap();
        let conversation = crate::googlechat::resolve_conversation(&state, &event).await.unwrap();
        let route = crate::googlechat::admit_message(&state, &event, &conversation).await.unwrap();
        assert!(route.matches("googlechat", account, base, "users/42"));
        assert_eq!(route.agent(), "finance");
        let reset = route.session_id();
        assert_ne!(reset, untouched);
        assert!(route.prepare_session(&state.ctx, &reset).await);
        assert!(route.allows_session(&state.ctx, &reset).await);
        let sessions = &state.ctx.session_manager;
        sessions.get_or_create(untouched, "dudu").await.unwrap();
        sessions.append_message(&reset, "user", "clear this session", 1).await.unwrap();
        sessions.append_message(untouched, "user", "keep this session", 1).await.unwrap();
        crate::googlechat::process_pubsub_event(&state, &event).await;
        assert!(observations(&f).is_empty());
        assert!(sessions.get_messages(&reset).await.unwrap().is_empty());
        let kept = sessions.get_messages(untouched).await.unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].content, "keep this session");
    }
}

#[tokio::test]
async fn rm148_recovery_tracks_actual_avatar_mention_and_channel_default() {
    let bucket = "googlechat:spaces/RECOVERY";
    for (enabled_mode, text, expected, legacy) in [
        (true, "hello", "finance", Route::Avatar("finance".into())),
        (true, "@sales hello", "sales", Route::Called { agent: "sales".into(), via_trigger: true }),
        (false, "hello", "sales", Route::Legacy),
    ] {
        let f = shared_fixture().await;
        enabled(&f, enabled_mode).await;
        if !enabled_mode {
            // The channel fallback differs from the main employee (recon G5).
            let path = f.home.path().join("agents/sales/agent.toml");
            let raw = std::fs::read_to_string(&path).unwrap();
            std::fs::write(path, raw.replace("allowed_channels = []", "allowed_channels = [\"googlechat\"]")).unwrap();
            f.state.ctx.registry.write().await.scan().await.unwrap();
        }
        assert_eq!(route_fixture(&f.state.ctx, false, true, bucket, "users/42", text).await, legacy);
        let routed_session = bind_shared_dm(&f, "spaces/RECOVERY", expected).await;
        let mut waiting = super::super::e2e_seam::arm_waiting(f.home.path());
        let observe = async {
            let entered = tokio::time::timeout(Duration::from_secs(10), waiting.entered.recv()).await.unwrap().unwrap();
            assert_eq!(entered.session_id, routed_session);
            let conn = rusqlite::Connection::open(f.home.path().join("googlechat_inbox.db")).unwrap();
            let (employee, session, app): (String, String, Option<String>) = conn.query_row(
                "SELECT employee_id,session_id,app_agent FROM pending_placeholders", [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            ).unwrap();
            assert_eq!(employee, expected);
            assert_eq!(session, routed_session);
            assert_eq!(app, None, "credentials still belong to the company app");
            entered.release.send(()).unwrap();
        };
        let event = dm("spaces/RECOVERY", text, "users/42");
        tokio::join!(turn(&f, &event), observe);
        let seen = observations(&f);
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].agent, expected);
        assert_eq!(seen[0].session, routed_session);
    }
}

#[tokio::test]
async fn rm148_missing_setting_is_legacy_but_malformed_setting_is_unbound() {
    let f = shared_fixture().await;
    let route = || route_fixture(&f.state.ctx, false, true, "googlechat:spaces/CONFIG", "users/42", "hello");
    assert_eq!(route().await, Route::Legacy);
    f.state.ctx.channel_settings.set("googlechat", "global", keys::UNBOUND_REPLY, "{unknown}").await.unwrap();
    assert_eq!(route().await, Route::Legacy, "off ignores unused onboarding settings");
    f.state.ctx.channel_settings.set("googlechat", "global", keys::SHARED_BOT_BINDING, "invalid").await.unwrap();
    assert!(matches!(route().await, Route::Unbound(_)));
}

#[tokio::test]
async fn rm148_shared_helper_honors_personal_restrictions_and_primary_fallback() {
    struct DenyPersonal;
    impl duduclaw_auth::acl::PersonalRestriction for DenyPersonal {
        fn denies(&self, _user: &str, agent: &str) -> bool { agent == "finance" }
    }
    let f = shared_fixture().await;
    assert_eq!(crate::shared_app_route::member_agent_route_under(
        &f.state.ctx, "googlechat", "users/42", None,
    ).await.as_deref(), Some("finance"));
    assert_eq!(crate::shared_app_route::member_agent_route_under(
        &f.state.ctx, "googlechat", "users/42", Some(&DenyPersonal),
    ).await, None, "a Personal denial cannot select the channel default");
    f.db.set_avatar_as(&f.admin, &f.member, None).unwrap();
    f.db.set_primary_agent(&f.member, Some("sales")).unwrap();
    assert_eq!(crate::shared_app_route::member_agent_route(
        &f.state.ctx, "googlechat", "users/42",
    ).await.as_deref(), Some("sales"));
}

#[tokio::test]
async fn rm182_both_ingresses_use_thread_keys_for_shared_and_dedicated_apps() {
    for http in [false, true] {
        for own in [false, true] {
            for is_dm in [false, true] {
                let f = shared_fixture().await;
                enabled(&f, true).await;
                let state = if own {
                    dedicated_test_app(&f, "sales")
                } else { f.state.clone() };
                let agent = if own { "sales" } else if is_dm { "finance" } else { "dudu" };
                if agent == "dudu" {
                    f.db.bind_agent(&f.member, agent, AccessLevel::Operator).unwrap();
                }
                let account = state.creds.client_email();
                let threads = ["one", "two"];
                let keys = threads.map(|thread| format!("googlechat:spaces/THREADS:thread:spaces/THREADS/threads/{thread}"));
                let bindings = keys.each_ref().map(|key| {
                    ("googlechat", account, key.as_str(), "users/42", f.member.as_str(), agent)
                });
                let (plan, digest) = crate::channel_routes::fixture_plan(f.home.path(), "thread-routes", &bindings);
                crate::channel_routes::apply(f.home.path(), &plan, &digest).unwrap();
                let mut observed_sessions = std::collections::HashSet::new();
                for (thread, key) in threads.into_iter().zip(keys) {
                    let mut event = if is_dm { dm("spaces/THREADS", "hello", "users/42") }
                        else { message_event("spaces/THREADS", "hello") };
                    let thread_name = format!("spaces/THREADS/threads/{thread}");
                    event["message"]["thread"] = json!({"name": &thread_name});
                    event["message"]["threadReply"] = json!(true);
                    let c = crate::googlechat::resolve_conversation(&state, &event).await.unwrap();
                    assert_eq!(c.is_dm(), is_dm);
                    assert_eq!(c.session_key(), key);
                    assert_eq!(c.delivery_thread(), Some(thread_name.as_str()));
                    let route = crate::googlechat::admit_message(&state, &event, &c).await.unwrap();
                    assert!(route.matches("googlechat", account, &key, "users/42"));
                    assert!(route.current(&state.ctx).await);
                    assert_eq!(route.agent(), agent);
                    let expected = route.session_id();
                    assert_ne!(expected, key);
                    assert!(observed_sessions.insert(expected.clone()));
                    if http {
                        let response = crate::googlechat::dispatch_event(state.clone(), Bytes::from(event.to_string())).await;
                        assert_eq!(response.status(), StatusCode::OK);
                        wait_text(&f.fake, &format!("Bearer tok-{account}"), &expected).await;
                    } else { crate::googlechat::process_pubsub_event(&state, &event).await; }
                    let seen = observations(&f);
                    assert_eq!(seen.len(), 1, "http={http}, own={own}, dm={is_dm}");
                    assert_eq!(seen[0].agent, agent);
                    assert_eq!(seen[0].session, expected);
                    assert!(chat_calls(&f.fake).iter().any(|(method, _, bearer, body)| method == "POST"
                        && bearer == &format!("Bearer tok-{account}")
                        && body.pointer("/thread/name").and_then(Value::as_str) == Some(thread_name.as_str())));
                }
            }
        }
    }
}

#[tokio::test]
async fn rm182_cross_space_thread_never_creates_placeholder_or_turn_on_either_ingress() {
    let f = shared_fixture().await;
    enabled(&f, true).await;
    let mut event = dm("spaces/SAFE", "hello", "users/42");
    event["message"]["thread"] = json!({"name":"spaces/OTHER/threads/forged"});
    let response = crate::googlechat::dispatch_event(f.state.clone(), Bytes::from(event.to_string())).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    crate::googlechat::process_pubsub_event(&f.state, &event).await;
    assert!(observations(&f).is_empty());
    assert!(chat_calls(&f.fake).is_empty());
    assert!(f.state.ctx.session_manager.list_sessions(None, 20).await.unwrap().is_empty());
}

fn with_probe_attachment(mut event: Value, space: &str) -> Value {
    event["message"]["attachment"] = json!([{
        "contentName": "unbound.txt",
        "contentType": "text/plain",
        "attachmentDataRef": {
            "resourceName": format!("{space}/messages/unbound/attachments/file"),
        },
    }]);
    event
}

async fn assert_unbound_without_effects(f: &SharedFixture, event: &Value) {
    let conversation = crate::googlechat::resolve_conversation(&f.state, event)
        .await
        .unwrap();
    assert!(
        crate::googlechat::admit_message(&f.state, event, &conversation)
            .await
            .is_none()
    );
    turn(
        f,
        &with_probe_attachment(event.clone(), conversation.space()),
    )
    .await;
    assert!(observations(f).is_empty(), "no model entry");
    assert!(
        replies(f).is_empty(),
        "Pub/Sub must not send a private setup reply"
    );
    assert!(
        f.state
            .ctx
            .session_manager
            .list_sessions(None, 20)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        !f.home.path().join("googlechat_inbox.db").exists(),
        "no placeholder store"
    );
    assert!(
        chat_queries(&f.fake)
            .iter()
            .all(|(path, _)| !path.contains("/attachments/"))
    );
    for agent in ["dudu", "finance", "sales"] {
        assert!(
            !f.home
                .path()
                .join("agents")
                .join(agent)
                .join("attachments")
                .exists()
        );
    }
}

#[tokio::test]
async fn rm246_unbound_googlechat_setup_requires_verified_http_dm() {
    let f = shared_fixture().await;
    let email = f.state.creds.client_email();
    let account = service_account(&f.fake, email);
    let encrypted = crate::config_crypto::encrypt_value(&account, f.home.path()).unwrap();
    std::fs::write(
        f.home.path().join("config.toml"),
        format!(
            "[channels]
googlechat_project_number = '666666666'
googlechat_service_account_json_enc = '{encrypted}'
",
        ),
    )
    .unwrap();
    let app = crate::googlechat::start_googlechat_webhook(f.home.path(), f.state.ctx.clone())
        .await
        .unwrap();
    let event = dm("spaces/SETUPDM", "hello", "users/42");
    let request = |audience: &str, event: &Value| {
        Request::post("/webhook/googlechat")
            .header("authorization", format!("Bearer {}", chat_jwt(audience)))
            .header("content-type", "application/json")
            .body(Body::from(event.to_string()))
            .unwrap()
    };
    assert_unbound_without_effects(&f, &event).await;
    let group = with_probe_attachment(
        message_event("spaces/SETUPGROUP", "hello"),
        "spaces/SETUPGROUP",
    );
    let event = with_probe_attachment(event, "spaces/SETUPDM");
    assert_eq!(
        app.clone()
            .oneshot(request("777777777", &event))
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        app.clone()
            .oneshot(request("666666666", &group))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert!(
        replies(&f).is_empty(),
        "wrong audience or shared space must not send a notice"
    );
    for _ in 0..2 {
        assert_eq!(
            app.clone()
                .oneshot(request("666666666", &event))
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
    }
    assert_eq!(
        replies(&f),
        vec![crate::channel_routes::SETUP_NOTICE],
        "only one fixed notice per DM window"
    );
    assert!(
        chat_queries(&f.fake)
            .iter()
            .all(|(path, _)| !path.contains("/attachments/"))
    );
    assert!(observations(&f).is_empty());
    assert!(
        f.state
            .ctx
            .session_manager
            .list_sessions(None, 20)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(!f.home.path().join("googlechat_inbox.db").exists());
}

async fn shared_dm_webhook(f: &SharedFixture) -> axum::Router {
    let email = f.state.creds.client_email();
    let account = service_account(&f.fake, email);
    let encrypted = crate::config_crypto::encrypt_value(&account, f.home.path()).unwrap();
    std::fs::write(
        f.home.path().join("config.toml"),
        format!(
            "[general]\ndefault_agent = \"dudu\"\n[channels]\ngooglechat_project_number = '555555555'\ngooglechat_service_account_json_enc = '{encrypted}'\n"
        ),
    )
    .unwrap();
    crate::googlechat::start_googlechat_webhook(f.home.path(), f.state.ctx.clone())
        .await
        .unwrap()
}

#[tokio::test]
async fn rm246_googlechat_shared_http_dm_routes_authorized_member_with_no_primary() {
    let f = shared_fixture().await;
    f.db.set_avatar_as(&f.admin, &f.member, None).unwrap();
    f.db.set_primary_agent(&f.member, None).unwrap();
    assert_eq!(f.db.member_avatar_or_primary(&f.member).unwrap(), None);
    enabled(&f, true).await;

    let email = f.state.creds.client_email();
    let space = "spaces/RM246HTTPDM";
    let session = format!("googlechat:{space}");
    let routed_session = bind_shared_dm(&f, space, "sales").await;
    let settings = &f.state.ctx.channel_settings;
    settings
        .set(
            "googlechat",
            "global",
            keys::ALLOWED_USERS,
            &json!(["users/42", session]).to_string(),
        )
        .await
        .unwrap();
    let app = shared_dm_webhook(&f).await;
    let mut event = dm(space, "Please prepare the figures.", "users/42");
    event["message"]["name"] = json!(format!("{space}/messages/normal-turn"));
    let request = Request::post("/webhook/googlechat")
        .header("authorization", format!("Bearer {}", chat_jwt("555555555")))
        .header("content-type", "application/json")
        .body(Body::from(event.to_string()))
        .unwrap();
    let response = tokio::time::timeout(Duration::from_secs(5), app.oneshot(request))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let text = format!("OWN_BOT_REPLY agent=sales session={routed_session}");
    wait_text(&f.fake, &format!("Bearer tok-{email}"), &text).await;

    let runs = observations(&f);
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0].session, routed_session);
    assert_eq!(runs[0].agent, "sales");
    assert_eq!(
        replies(&f)
            .iter()
            .filter(|value| value.contains("OWN_BOT_REPLY"))
            .count(),
        1
    );
    assert!(
        f.state
            .ctx
            .session_manager
            .session_matches_agent(&routed_session, "sales")
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn rm246_googlechat_shared_http_dm_denies_space_policy_before_ordinary_effects() {
    let f = shared_fixture().await;
    let space = "spaces/RM246HTTPPOLICY";
    let session = format!("googlechat:{space}");
    bind_shared_dm(&f, space, "sales").await;
    f.state
        .ctx
        .channel_settings
        .set(
            "googlechat",
            "global",
            keys::BLOCKED_USERS,
            &json!([session]).to_string(),
        )
        .await
        .unwrap();
    let app = shared_dm_webhook(&f).await;
    let mut event = dm(space, "Please prepare the figures.", "users/42");
    event["message"]["name"] = json!(format!("{space}/messages/normal-turn"));
    let request = Request::post("/webhook/googlechat")
        .header("authorization", format!("Bearer {}", chat_jwt("555555555")))
        .header("content-type", "application/json")
        .body(Body::from(event.to_string()))
        .unwrap();
    let response = tokio::time::timeout(Duration::from_secs(5), app.oneshot(request))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(f.state.ctx.googlechat_queue.active(), 0);
    assert!(chat_calls(&f.fake).is_empty());
    assert!(
        !f.db
            .matches_googlechat_dm(&f.member, f.state.creds.client_email(), space, "users/42")
            .unwrap()
    );
    assert!(observations(&f).is_empty());
    assert!(!f.home.path().join("googlechat_inbox.db").exists());
    assert!(!f.home.path().join("googlechat_space_apps.json").exists());
    assert!(
        f.state
            .ctx
            .session_manager
            .list_sessions(None, 20)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn rm246_googlechat_shared_http_dm_pairing_hint_has_no_placeholder() {
    let f = shared_fixture().await;
    let space = "spaces/RM246HTTPPAIR";
    bind_shared_dm(&f, space, "sales").await;
    f.state
        .ctx
        .channel_settings
        .set("googlechat", "global", keys::REQUIRE_PAIRING, "true")
        .await
        .unwrap();
    let app = shared_dm_webhook(&f).await;
    let event = dm(space, "Please prepare the figures.", "users/42");
    let request = Request::post("/webhook/googlechat")
        .header("authorization", format!("Bearer {}", chat_jwt("555555555")))
        .header("content-type", "application/json")
        .body(Body::from(event.to_string()))
        .unwrap();
    let response = tokio::time::timeout(Duration::from_secs(5), app.oneshot(request))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        replies(&f),
        vec!["🔒 尚未配對。請向管理員索取配對碼，並輸入：/pair <配對碼>"]
    );
    assert_eq!(f.state.ctx.googlechat_queue.active(), 0);
    assert!(observations(&f).is_empty());
    assert!(!f.home.path().join("googlechat_inbox.db").exists());
}

#[tokio::test]
async fn rm246_googlechat_policy_changed_during_model_cleans_only_existing_placeholder() {
    let f = shared_fixture().await;
    let space = "spaces/OUTBOUNDE2E";
    let routed_session = bind_shared_dm(&f, space, "sales").await;
    let mut waiting = super::super::e2e_seam::arm_waiting(f.home.path());
    let app = shared_dm_webhook(&f).await;
    let mut event = dm(space, "Please prepare the figures.", "users/42");
    event["message"]["name"] = json!(format!("{space}/messages/normal-turn"));
    let request = Request::post("/webhook/googlechat")
        .header("authorization", format!("Bearer {}", chat_jwt("555555555")))
        .header("content-type", "application/json")
        .body(Body::from(event.to_string()))
        .unwrap();
    let response = tokio::time::timeout(Duration::from_secs(5), app.oneshot(request))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let turn = tokio::time::timeout(Duration::from_secs(5), waiting.entered.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(turn.session_id, routed_session);
    let calls = chat_calls(&f.fake);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "POST");
    assert_eq!(calls[0].3["text"], "🤔 思考中…");

    f.state
        .ctx
        .channel_settings
        .set(
            "googlechat",
            "global",
            keys::BLOCKED_USERS,
            &json!([format!("googlechat:{space}")]).to_string(),
        )
        .await
        .unwrap();
    turn.release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !chat_calls(&f.fake)
            .iter()
            .any(|(method, _, _, _)| method == "DELETE")
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let calls = chat_calls(&f.fake);
    assert_eq!(
        calls.iter().map(|call| call.0.as_str()).collect::<Vec<_>>(),
        ["POST", "DELETE"]
    );
    assert!(
        calls[1]
            .1
            .starts_with(&format!("/{space}/messages/client-"))
    );
    assert_eq!(calls[0].2, calls[1].2);
}
