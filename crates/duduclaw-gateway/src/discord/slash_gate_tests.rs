//! Every Discord slash command and component press passes the DuDuClaw
//! access policy on the real invoker before dispatch (security review H3),
//! fail-closed (H1). Discord permissions only narrow it.

use super::*;
use crate::channel_reply::access_gate_tests::{break_settings_store, reply_ctx};

async fn gate(ctx: &ReplyContext, guild: &str, user: &str) -> Option<String> {
    discord_interaction_gate(ctx, "A1", guild, "C1", user, "").await
}

#[tokio::test]
async fn blocked_member_is_refused_before_any_slash_command() {
    let home = tempfile::tempdir().unwrap();
    let ctx = reply_ctx(home.path());
    assert_eq!(gate(&ctx, "G1", "H1").await, None, "no policy: open");
    assert_eq!(gate(&ctx, "", "H1").await, None, "no policy: open in a DM");
    ctx.channel_settings
        .set("discord", "global", keys::BLOCKED_USERS, r#"["H1"]"#)
        .await
        .unwrap();
    assert_eq!(gate(&ctx, "G1", "H1").await.as_deref(), Some(""));
    assert_eq!(gate(&ctx, "", "H1").await.as_deref(), Some(""));
    assert_eq!(gate(&ctx, "G1", "H2").await, None);
    // An interaction without a user never runs once a policy exists.
    assert!(gate(&ctx, "G1", "").await.is_some());
}

#[tokio::test]
async fn pairing_policy_answers_with_the_pairing_hint() {
    let home = tempfile::tempdir().unwrap();
    let ctx = reply_ctx(home.path());
    ctx.channel_settings
        .set("discord", "global", keys::REQUIRE_PAIRING, "true")
        .await
        .unwrap();
    let hint = gate(&ctx, "G1", "H1").await.unwrap();
    assert!(hint.starts_with('🔒'), "{hint}");
}

#[tokio::test]
async fn unreadable_policy_denies_slash_commands() {
    for broken in ["sql", "json", "bool"] {
        let home = tempfile::tempdir().unwrap();
        let ctx = reply_ctx(home.path());
        match broken {
            "sql" => break_settings_store(home.path()),
            "json" => ctx
                .channel_settings
                .set("discord", "global", keys::BLOCKED_USERS, "nope")
                .await
                .unwrap(),
            _ => ctx
                .channel_settings
                .set("discord", "global", keys::REQUIRE_PAIRING, "maybe")
                .await
                .unwrap(),
        }
        assert_eq!(gate(&ctx, "G1", "H1").await.as_deref(), Some(""), "{broken}");
        assert_eq!(gate(&ctx, "", "H1").await.as_deref(), Some(""), "{broken} DM");
    }
}

#[tokio::test]
async fn unauthorised_guild_is_refused_for_every_command() {
    let home = tempfile::tempdir().unwrap();
    let ctx = reply_ctx(home.path());
    ctx.channel_settings
        .set("discord", "global", keys::ALLOWED_GUILDS, r#"["G-ok"]"#)
        .await
        .unwrap();
    assert!(gate(&ctx, "G1", "H1").await.is_some_and(|reply| reply.starts_with('❌')));
    assert_eq!(gate(&ctx, "G-ok", "H1").await, None);
}

#[tokio::test]
async fn management_reply_rechecks_actor_access_but_empty_ack_can_still_complete() {
    let home = tempfile::tempdir().unwrap();
    let ctx = Arc::new(reply_ctx(home.path()));
    let provider = crate::test_channel_provider::TestChannelProvider::start().await;
    let http = reqwest::Client::new();
    let access = DiscordManagementAccess::new(&ctx, "A1", "G1", "C1", "H1");

    let reply = || send_interaction_response(
        &http, "first", &provider.token, 4,
        Some(json!({"content": "Test settings", "flags": 64})),
    );
    assert!(crate::channel_routes::check_transport(access.clone(), reply()).await);
    assert_eq!(provider.requests().len(), 1);

    ctx.channel_settings
        .set("discord", "global", keys::BLOCKED_USERS, r#"["H1"]"#)
        .await
        .unwrap();
    assert!(!crate::channel_routes::check_transport(access, reply()).await);
    assert_eq!(provider.requests().len(), 1);

    assert!(send_interaction_response(&http, "second", &provider.token, 6, None).await);
    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].body, json!({"type": 6, "data": {}}));
}

/// Structural: the gate runs once before the slash-command `match` and
/// before any component action, so no arm can be reached without it.
#[test]
fn gate_precedes_every_dispatch() {
    const SRC: &str = include_str!("../discord.rs");
    for (handler, dispatch) in [
        ("async fn handle_slash_command(", "match cmd_name {"),
        ("async fn handle_component_interaction(", "parse_gintent_action(custom_id)"),
    ] {
        let (_, body) = SRC.split_once(handler).expect("handler moved");
        let gate_at = body.find("discord_interaction_gate(").expect("gate missing");
        let dispatch_at = body.find(dispatch).expect("dispatch moved");
        assert!(gate_at < dispatch_at, "{handler} dispatches before the access gate");
    }
}

#[tokio::test]
async fn rm246_discord_interaction_controls_never_use_a_legacy_session_target() {
    use crate::channel_routes;
    use duduclaw_auth::{AccessLevel, UserDb, UserRole};

    let (home, ctx, _runtime, _calls) =
        crate::channel_reply::entry_gate_test_helpers::owned_channel(
            duduclaw_core::types::RuntimeType::Codex,
        ).await;
    let ctx = Arc::new(ctx);
    let db = UserDb::new(&home.path().join("users.db")).unwrap();
    let user = db.create_user(
        "interaction-controls@example.test", "Controls test", "Synthetic-234567", UserRole::Employee,
    ).unwrap();
    db.bind_channel_identity(&user.id, "discord", "42", true).unwrap();
    db.bind_agent(&user.id, "worker", AccessLevel::Operator).unwrap();
    let admin = db.create_user(
        "control-admin@example.test", "Controls admin", "Synthetic-234567", UserRole::Admin,
    ).unwrap();
    db.bind_channel_identity(&admin.id, "discord", "43", true).unwrap();
    db.bind_agent(&admin.id, "worker", AccessLevel::Operator).unwrap();
    let rows = [
        ("discord", "321", "discord:123", "42", user.id.as_str(), "worker"),
        ("discord", "321", "discord:124", "42", user.id.as_str(), "worker"),
        ("discord", "321", "discord:225", "42", user.id.as_str(), "worker"),
        ("discord", "321", "discord:225", "43", admin.id.as_str(), "worker"),
    ];
    let (path, digest) = channel_routes::fixture_plan(home.path(), "interaction-controls", &rows);
    channel_routes::apply(home.path(), &path, &digest).unwrap();
    let first = channel_routes::admit(&ctx, "discord", "321", "discord:123", "42").await.unwrap();
    let second = channel_routes::admit(&ctx, "discord", "321", "discord:124", "42").await.unwrap();
    let first_session = first.open_turn_session(&ctx, "discord:123").await.unwrap();
    let second_session = second.open_turn_session(&ctx, "discord:124").await.unwrap();
    let provider = crate::test_channel_provider::TestChannelProvider::start().await;
    let http = reqwest::Client::new();
    let component = |payload: &str| json!({
        "type": 3, "channel_id": "123", "channel": {"id":"123","type":1},
        "user":{"id":"42"}, "data":{"custom_id":format!("duduclaw:new_session:{payload}")}
    });
    handle_component_interaction(
        &component(&second.session_id()), "500", &provider.token, "321", &http, &ctx, None,
    ).await;
    assert_eq!(provider.requests()[0].body["type"], 6);
    assert!(first.session_current(&ctx, "discord:123", &first_session.created_at).await);
    assert!(second.session_current(&ctx, "discord:124", &second_session.created_at).await);

    handle_component_interaction(
        &component("discord:123"), "501", &provider.token, "321", &http, &ctx, None,
    ).await;
    let receipt = &provider.requests()[1].body;
    assert_eq!(receipt["type"], 4);
    assert_eq!(receipt["data"]["flags"], 64);
    assert!(!first.session_current(&ctx, "discord:123", &first_session.created_at).await);
    assert!(second.session_current(&ctx, "discord:124", &second_session.created_at).await);

    let command = |channel: &str| json!({
        "type":2, "channel_id":channel, "user":{"id":"42"}, "data":{"name":"status"}
    });
    handle_slash_command(
        &command("123"), "502", &provider.token, "99", "321", &http, &provider.token, &ctx, None,
    ).await;
    let receipt = &provider.requests()[2].body["data"];
    assert_eq!(receipt["flags"], 64);
    let description = receipt["embeds"][0]["description"].as_str().unwrap();
    assert!(description.contains("(worker)"));
    assert!(!description.contains("Wrong Main"));

    handle_slash_command(
        &command("999"), "503", &provider.token, "99", "321", &http, &provider.token, &ctx, None,
    ).await;
    let requests = provider.requests();
    let refused = &requests[3].body["data"];
    assert_eq!(refused["content"], channel_routes::SETUP_NOTICE);
    assert!(refused.get("embeds").is_none());

    let employee = channel_routes::admit(&ctx, "discord", "321", "discord:225", "42").await.unwrap();
    let employee_session = employee.open_turn_session(&ctx, "discord:225").await.unwrap();
    let manager = channel_routes::admit(&ctx, "discord", "321", "discord:225", "43").await.unwrap();
    let manager_session = manager.open_turn_session(&ctx, "discord:225").await.unwrap();
    let group_component = |sender: &str| json!({
        "type":3, "channel_id":"225", "guild_id":"700",
        "channel":{"id":"225","guild_id":"700","type":0},
        "member":{"user":{"id":sender}},
        "data":{"custom_id":"duduclaw:new_session:discord:225"}
    });
    handle_component_interaction(
        &group_component("42"), "504", &provider.token, "321", &http, &ctx, None,
    ).await;
    assert_eq!(provider.requests()[4].body["data"]["content"], crate::chat_commands::GROUP_RESET_REFUSED);
    assert!(employee.session_current(&ctx, "discord:225", &employee_session.created_at).await);
    handle_component_interaction(
        &group_component("43"), "505", &provider.token, "321", &http, &ctx, None,
    ).await;
    assert_eq!(provider.requests()[5].body["type"], 4);
    assert!(!manager.session_current(&ctx, "discord:225", &manager_session.created_at).await);
    assert!(employee.session_current(&ctx, "discord:225", &employee_session.created_at).await);

}
