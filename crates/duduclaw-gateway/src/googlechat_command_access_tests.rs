//! Google Chat commands (HTTP endpoint and Pub/Sub share `handle_message`)
//! run behind `command_preflight`: a policy that cannot be read or parsed
//! denies (security review H1); no policy keeps a personal install open.

use crate::channel_reply::access_gate_tests::{break_settings_store, reply_ctx};
use crate::channel_settings::keys;
use crate::chat_commands::CommandOrigin;

fn origin<'a>(sender: &'a str, text: &'a str) -> CommandOrigin<'a> {
    CommandOrigin {
        channel: "googlechat",
        gate_session: "googlechat:spaces/A",
        command_session: "googlechat:spaces/A",
        sender: crate::ccr_runtime::reply_principal_for_sender(sender),
        text,
        shared: true,
    }
}

async fn preflight(ctx: &crate::channel_reply::ReplyContext, sender: &str, text: &str) -> Option<String> {
    let cmd = crate::chat_commands::parse_command(text, None).unwrap();
    crate::chat_commands::command_preflight(&cmd, ctx, &origin(sender, text)).await
}

#[tokio::test]
async fn no_policy_allows_commands() {
    let home = tempfile::tempdir().unwrap();
    let ctx = reply_ctx(home.path());
    for text in ["/status", "/help", "/undo"] {
        assert_eq!(preflight(&ctx, "users/a", text).await, None, "{text}");
    }
}

#[tokio::test]
async fn unreadable_policy_denies_commands() {
    for broken in ["sql", "json", "bool"] {
        let home = tempfile::tempdir().unwrap();
        let ctx = reply_ctx(home.path());
        match broken {
            "sql" => break_settings_store(home.path()),
            "json" => ctx
                .channel_settings
                .set("googlechat", "global", keys::BLOCKED_USERS, "[users/x")
                .await
                .unwrap(),
            _ => ctx
                .channel_settings
                .set("googlechat", "global", keys::REQUIRE_PAIRING, "on")
                .await
                .unwrap(),
        }
        for text in ["/status", "/undo", "/new"] {
            assert_eq!(preflight(&ctx, "users/a", text).await.as_deref(), Some(""), "{broken} {text}");
        }
    }
}

#[tokio::test]
async fn unidentified_sender_is_denied_once_a_policy_exists() {
    let home = tempfile::tempdir().unwrap();
    let ctx = reply_ctx(home.path());
    ctx.channel_settings
        .set("googlechat", "global", keys::BLOCKED_USERS, r#"["users/bad"]"#)
        .await
        .unwrap();
    assert_eq!(preflight(&ctx, "unknown", "/status").await.as_deref(), Some(""));
    assert_eq!(preflight(&ctx, "users/bad", "/status").await.as_deref(), Some(""));
    assert_eq!(preflight(&ctx, "users/good", "/status").await, None);
}

fn threaded(space: &str, thread: &str, dm: bool) -> crate::googlechat_conversation::GoogleChatConversation {
    crate::googlechat_conversation::GoogleChatConversation::from_event(
        &serde_json::json!({"space":{"name":space},"message":{
            "thread":{"name":format!("{space}/threads/{thread}")},"threadReply":true}}), dm, false,
    ).unwrap()
}

#[tokio::test]
async fn rm182_group_new_requires_manager_and_clears_only_current_thread_agent() {
    use std::sync::Arc;

    use duduclaw_auth::{AccessLevel, UserDb, UserRole};
    use serde_json::json;

    use crate::googlechat::{
        GoogleChatCreds, GoogleChatState, admit_message, process_pubsub_conversation,
        resolve_conversation,
    };
    use crate::googlechat_inbox::{
        Inbox,
        thread_history::{Author, Scope},
    };

    const APP: &str = "rm182-command@example.invalid";
    const AGENT: &str = "sales";
    const OLD_MESSAGE: &str = "spaces/A/messages/previous";
    const RESET_TIME: &str = "2026-12-20T00:00:00Z";

    let home = tempfile::tempdir().unwrap();
    let ctx = Arc::new(reply_ctx(home.path()));
    for agent in [AGENT, "hr"] {
        crate::trigger_route::tests::write_agent(
            &home.path().join("agents"),
            agent,
            agent,
            "",
            "specialist",
            "",
        );
    }
    ctx.registry.write().await.scan().await.unwrap();

    // This credential can supply an account identity but cannot sign outbound requests.
    let creds = GoogleChatCreds::candidate(
        r#"{"client_email":"rm182-command@example.invalid","private_key":"not-a-key"}"#,
    )
    .unwrap();
    let state = Arc::new(GoogleChatState {
        ctx: ctx.clone(),
        creds: Arc::new(creds),
        agent: None,
    });

    let manager_message = json!({
        "type": "MESSAGE",
        "space": {"name": "spaces/A", "spaceType": "SPACE"},
        "message": {
            "name": "spaces/A/messages/clear",
            "createTime": RESET_TIME,
            "text": "/new",
            "sender": {"name": "users/2", "type": "HUMAN"},
            "thread": {"name": "spaces/A/threads/one"}
        }
    });
    let conversation = resolve_conversation(&state, &manager_message)
        .await
        .unwrap();
    assert!(conversation.allows_public_history(&manager_message["message"]));
    assert_eq!(conversation.delivery_thread(), Some("spaces/A/threads/one"));
    let sibling = threaded("spaces/A", "two", false);
    let dm = threaded("spaces/DM", "one", true);

    let db = UserDb::new(&home.path().join("users.db")).unwrap();
    let admin = db
        .create_user(
            "admin@rm182.test",
            "Admin",
            "AdminPass-12345",
            UserRole::Admin,
        )
        .unwrap();
    let manager = db
        .create_user(
            "manager@rm182.test",
            "Manager",
            "ManagerPass-12345",
            UserRole::Manager,
        )
        .unwrap();
    let member = db
        .create_user(
            "member@rm182.test",
            "Member",
            "MemberPass-12345",
            UserRole::Employee,
        )
        .unwrap();
    for (sender, account) in [
        ("users/1", &admin),
        ("users/2", &manager),
        ("users/3", &member),
    ] {
        db.bind_channel_identity(&account.id, "googlechat", sender, true)
            .unwrap();
        db.bind_agent(&account.id, AGENT, AccessLevel::Operator)
            .unwrap();
    }
    let bindings = [
        (
            "googlechat",
            APP,
            conversation.session_key(),
            "users/1",
            admin.id.as_str(),
            AGENT,
        ),
        (
            "googlechat",
            APP,
            conversation.session_key(),
            "users/2",
            manager.id.as_str(),
            AGENT,
        ),
        (
            "googlechat",
            APP,
            conversation.session_key(),
            "users/3",
            member.id.as_str(),
            AGENT,
        ),
        (
            "googlechat",
            APP,
            sibling.session_key(),
            "users/2",
            manager.id.as_str(),
            AGENT,
        ),
    ];
    let (plan, digest) =
        crate::channel_routes::fixture_plan(home.path(), "rm182-shared-reset", &bindings);
    crate::channel_routes::apply(home.path(), &plan, &digest).unwrap();

    let manager_route = admit_message(&state, &manager_message, &conversation)
        .await
        .unwrap();
    let current = manager_route
        .open_turn_session(&ctx, conversation.session_key())
        .await
        .unwrap()
        .id;
    let mut member_message = manager_message.clone();
    member_message["message"]["name"] = json!("spaces/A/messages/refused");
    member_message["message"]["sender"]["name"] = json!("users/3");
    let member_route = admit_message(&state, &member_message, &conversation)
        .await
        .unwrap();
    let member_session = member_route
        .open_turn_session(&ctx, conversation.session_key())
        .await
        .unwrap()
        .id;
    assert_ne!(member_session, current);

    let untouched = [
        member_session,
        sibling.session_for(Some(AGENT)),
        conversation.session_for(Some("hr")),
        conversation.gate_session().to_owned(),
    ];
    for sid in std::iter::once(&current).chain(untouched.iter()) {
        ctx.session_manager.get_or_create(sid, AGENT).await.unwrap();
        ctx.session_manager
            .append_message(sid, "user", "KEEP-ME", 1)
            .await
            .unwrap();
        ctx.session_manager
            .set_pinned(sid, "PIN-MARKER")
            .await
            .unwrap();
        ctx.session_manager
            .record_tool_reference(
                sid,
                AGENT,
                "gmail_create_draft",
                &json!({"_meta":{"duduclaw_created_ref":{"id":"draft-182","label":"draft"}}}),
            )
            .await
            .unwrap();
    }

    let inbox = Inbox::shared(home.path()).unwrap();
    let selected = Scope::new(APP, conversation.session_key(), AGENT).unwrap();
    let other_scopes = [
        Scope::new(APP, sibling.session_key(), AGENT).unwrap(),
        Scope::new(APP, conversation.session_key(), "hr").unwrap(),
    ];
    for scope in std::iter::once(&selected).chain(&other_scopes) {
        inbox
            .record_thread_message(scope, Author::Member, OLD_MESSAGE, Some(1))
            .unwrap();
        assert_eq!(
            inbox.thread_messages(scope, "").unwrap().receipts[0].name,
            OLD_MESSAGE
        );
    }

    let cmd = crate::chat_commands::parse_command("/new", None).unwrap();
    for sender in ["users/1", "users/2", "users/3"] {
        let origin = CommandOrigin {
            channel: "googlechat",
            gate_session: conversation.gate_session(),
            command_session: &current,
            sender,
            text: "/new",
            shared: true,
        };
        let refusal = crate::chat_commands::command_preflight(&cmd, &ctx, &origin).await;
        if sender == "users/3" {
            assert_eq!(
                refusal.as_deref(),
                Some(crate::chat_commands::GROUP_RESET_REFUSED)
            );
        } else {
            assert_eq!(refusal, None);
        }
    }

    process_pubsub_conversation(&state, &member_message, &conversation, member_route).await;
    assert_eq!(inbox.thread_cutoff(&selected).unwrap(), None);
    assert_eq!(
        inbox.thread_messages(&selected, "").unwrap().receipts[0].name,
        OLD_MESSAGE
    );
    assert_eq!(
        ctx.session_manager
            .history_snapshot(&current)
            .await
            .unwrap()
            .messages
            .len(),
        1
    );

    process_pubsub_conversation(
        &state,
        &manager_message,
        &conversation,
        manager_route.clone(),
    )
    .await;
    let reset = chrono::DateTime::parse_from_rfc3339(RESET_TIME)
        .unwrap()
        .timestamp_nanos_opt();
    assert_eq!(inbox.thread_cutoff(&selected).unwrap(), reset);
    assert!(
        inbox
            .thread_messages(&selected, "")
            .unwrap()
            .receipts
            .is_empty()
    );
    for scope in &other_scopes {
        assert_eq!(inbox.thread_cutoff(scope).unwrap(), None);
        assert_eq!(
            inbox.thread_messages(scope, "").unwrap().receipts[0].name,
            OLD_MESSAGE
        );
    }
    manager_route
        .open_turn_session(&ctx, conversation.session_key())
        .await
        .unwrap();
    assert!(
        ctx.session_manager
            .history_snapshot(&current)
            .await
            .unwrap()
            .messages
            .is_empty()
    );
    assert!(
        ctx.session_manager
            .get_pinned(&current)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        ctx.session_manager
            .tool_refs_context(&current)
            .await
            .unwrap()
            .is_empty()
    );
    for sid in &untouched {
        assert_eq!(
            ctx.session_manager
                .history_snapshot(sid)
                .await
                .unwrap()
                .messages
                .len(),
            1
        );
        assert_eq!(
            ctx.session_manager.get_pinned(sid).await.unwrap(),
            "PIN-MARKER"
        );
        assert!(
            ctx.session_manager
                .tool_refs_context(sid)
                .await
                .unwrap()
                .contains("draft-182")
        );
    }

    let dm_key = dm.session_for(Some(AGENT));
    let dm_origin = CommandOrigin {
        channel: "googlechat",
        gate_session: dm.gate_session(),
        command_session: &dm_key,
        sender: "users/3",
        text: "/new",
        shared: !dm.is_dm(),
    };
    assert_eq!(
        crate::chat_commands::command_preflight(&cmd, &ctx, &dm_origin).await,
        None
    );
}

#[tokio::test]
async fn rm182_thread_commands_keep_space_permission_and_pairing_scope() {
    let home = tempfile::tempdir().unwrap();
    let ctx = reply_ctx(home.path());
    ctx.channel_settings.set("googlechat", "global", keys::BLOCKED_USERS, r#"["googlechat:spaces/A"]"#).await.unwrap();
    let c = threaded("spaces/A", "one", false);
    let key = c.session_for(Some("sales"));
    let cmd = crate::chat_commands::parse_command("/status", None).unwrap();
    let origin = CommandOrigin { channel: "googlechat", gate_session: c.gate_session(),
        command_session: &key, sender: "users/1", text: "/status", shared: true };
    assert_eq!(crate::chat_commands::command_preflight(&cmd, &ctx, &origin).await.as_deref(), Some(""));
}

#[tokio::test]
async fn rm182_takeover_is_space_wide_but_records_each_thread_separately() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.toml"), "[takeover]\nenabled = true\n").unwrap();
    let ctx = reply_ctx(home.path());
    let a = threaded("spaces/A", "one", false);
    let b = threaded("spaces/A", "two", false);
    crate::takeover::begin_takeover(home.path(), a.gate_session(), "sales", "users/1", "Manager",
        &duduclaw_core::takeover_state::TakeoverConfig::default()).await.unwrap();
    for c in [&a, &b] {
        assert_eq!(crate::takeover::intercept(&ctx, c.session_key(), "users/2", "HUMAN-TURN").await,
            Some(crate::takeover::Intercepted::Silent));
        assert_eq!(ctx.session_manager.history_snapshot(c.session_key()).await.unwrap().messages.len(), 1);
    }
    assert!(ctx.session_manager.history_snapshot(a.gate_session()).await.unwrap().messages.is_empty());
}
