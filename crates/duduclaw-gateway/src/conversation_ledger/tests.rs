use super::*;
use super::landing::{candidate_session_ids, with_agent_buckets};
use crate::session::SessionManager;
use crate::session_notice::NoticeKind;
use duduclaw_agent::registry::AgentRegistry;
use rusqlite::Connection;
use std::{path::Path, sync::Arc};

fn db(home: &Path) -> Connection { Connection::open(home.join("sessions.db")).unwrap() }

fn notice() -> OutboundNotice {
    OutboundNotice { kind: NoticeKind::EmployeeNotice, source: "employee".into(), name: "通知".into(),
        text: "中文🙂 已送出的內容".into(), sent_at: "2026-12-02T01:00:00Z".into(), platform_ids: vec![] }
}

async fn fixture() -> (tempfile::TempDir, AgentRegistry) {
    let tmp = tempfile::tempdir().unwrap();
    let agents = tmp.path().join("agents");
    crate::trigger_route::tests::write_agent(&agents, "main", "Main", "@main", "main", "");
    crate::trigger_route::tests::write_agent(&agents, "avatar", "Avatar", "@avatar", "specialist", "");
    let mut registry = AgentRegistry::new(agents);
    registry.scan().await.unwrap();
    std::fs::write(tmp.path().join("config.toml"), "[general]\ndefault_agent = \"main\"\n").unwrap();
    SessionManager::new(&tmp.path().join("sessions.db")).unwrap();
    (tmp, registry)
}

fn bind_member(home: &Path, channel: &str, principal: &str, verified: bool) -> duduclaw_auth::UserDb {
    use duduclaw_auth::{AccessLevel, UserDb, UserRole};
    let users = UserDb::new(&home.join("users.db")).unwrap();
    let user = users.create_user("member@ledger.test", "Member", "MemberPass-12345", UserRole::Admin).unwrap();
    users.bind_agent(&user.id, "avatar", AccessLevel::Owner).unwrap();
    users.set_avatar_as(&user.id, &user.id, Some("avatar")).unwrap();
    users.bind_channel_identity(&user.id, channel, principal, verified).unwrap();
    users
}

fn bind_googlechat_member(home: &Path) -> duduclaw_auth::UserDb {
    let users = bind_member(home, "googlechat", "users/42", true);
    users.record_googlechat_dm("shared@ledger-test.iam.gserviceaccount.com", "spaces/A", "users/42").unwrap();
    users
}

async fn seed(home: &Path, session: &str, owner: &str) {
    let manager = SessionManager::new(&home.join("sessions.db")).unwrap();
    crate::session_origin::ensure_turn_session(&manager, session, owner).await.unwrap();
}

fn count(home: &Path, table: &str) -> i64 {
    db(home).query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0)).unwrap()
}

#[tokio::test]
async fn employee_bot_uses_only_its_bucket_and_stamps_predicted_owner() {
    let (tmp, registry) = fixture().await;
    seed(tmp.path(), "line:U42", "main").await;
    let landing = resolve_landing(tmp.path(), "line", "U42", None, Some("avatar"), "sender", Some(&registry)).await.unwrap();
    assert_eq!(landing.session, "line:U42#agent:avatar");
    assert_eq!(landing.owner, "avatar");
    assert_eq!(count(tmp.path(), "sessions"), 1, "resolution does not create the bucket");
    let id = record_outbound(tmp.path(), &landing, &notice()).await.unwrap().unwrap();
    let row: (String, Option<String>) = db(tmp.path()).query_row(
        "SELECT origin_kind, owner_user_id FROM sessions WHERE id=?1", [&landing.session],
        |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!(row, ("channel".into(), None));
    let (sid, body): (String, String) = db(tmp.path()).query_row(
        "SELECT session_id, content FROM session_messages WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!(sid, landing.session);
    assert!(body.contains("from=\"sender\""));
    assert!(crate::session_notice::display_text(&body, Some("employee_notice")).contains("〔由 sender 送出〕"));
}

#[tokio::test]
async fn shared_verified_member_uses_avatar_not_sending_employee_or_base() {
    let (tmp, registry) = fixture().await;
    let _users = bind_googlechat_member(tmp.path());
    seed(tmp.path(), "googlechat:spaces/A", "main").await;
    let landing = resolve_landing(tmp.path(), "googlechat", "spaces/A", None, None, "sender", Some(&registry)).await.unwrap();
    assert_eq!(landing.session, "googlechat:spaces/A#agent:avatar");
    assert_eq!(landing.owner, "avatar");
    record_outbound(tmp.path(), &landing, &notice()).await.unwrap();
    assert_eq!(db(tmp.path()).query_row("SELECT count(*) FROM session_messages WHERE session_id='googlechat:spaces/A'", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
}

#[tokio::test]
async fn unverified_googlechat_member_uses_base_with_predicted_responder() {
    let (tmp, registry) = fixture().await;
    let users = bind_googlechat_member(tmp.path());
    let user = users.find_verified_user_id_by_channel("googlechat", "users/42").unwrap().unwrap();
    users.bind_channel_identity(&user, "googlechat", "users/42", false).unwrap();

    let landing = resolve_landing(tmp.path(), "googlechat", "spaces/A", None, None, "sender", Some(&registry)).await.unwrap();
    assert_eq!(landing.session, "googlechat:spaces/A");
    assert_eq!(landing.owner, "main");
    assert_eq!(count(tmp.path(), "sessions"), 0);
}

#[tokio::test]
async fn telegram_chat_only_routes_refuse_and_never_write_history() {
    for verified in [false, true] {
        let (tmp, registry) = fixture().await;
        let _users = bind_member(tmp.path(), "telegram", "42", verified);
        for (chat, thread, sender_agent) in [
            ("42", None, None),
            ("-42", Some("7"), None),
            ("42", None, Some("avatar")),
        ] {
            assert_eq!(resolve_landing(tmp.path(), "telegram", chat, thread, sender_agent, "sender", Some(&registry)).await.unwrap_err(), OutboundSkip::NoLanding);
        }
        assert_eq!(count(tmp.path(), "sessions"), 0);
        assert_eq!(count(tmp.path(), "session_messages"), 0);
        assert_eq!(count(tmp.path(), "message_session_map"), 0);
    }
}

#[tokio::test]
async fn unavailable_avatar_follows_the_incoming_base_route() {
    let (tmp, registry) = fixture().await;
    let _users = bind_googlechat_member(tmp.path());
    let empty = AgentRegistry::new(registry.agents_dir().to_owned());
    seed(tmp.path(), "googlechat:spaces/A", "main").await;
    let landing = resolve_landing(tmp.path(), "googlechat", "spaces/A", None, None, "sender", Some(&empty)).await.unwrap();
    assert_eq!(landing.session, "googlechat:spaces/A");
}

#[tokio::test]
async fn without_registry_member_requires_existing_bucket_and_never_falls_back_to_base() {
    let (tmp, _) = fixture().await;
    let _users = bind_googlechat_member(tmp.path());
    seed(tmp.path(), "googlechat:spaces/A", "main").await;
    assert_eq!(resolve_landing(tmp.path(), "googlechat", "spaces/A", None, None, "sender", None).await.unwrap_err(), OutboundSkip::NoLanding);
    seed(tmp.path(), "googlechat:spaces/A#agent:avatar", "avatar").await;
    let landing = resolve_landing(tmp.path(), "googlechat", "spaces/A", None, None, "sender", None).await.unwrap();
    assert_eq!(landing.session, "googlechat:spaces/A#agent:avatar");
}

#[tokio::test]
async fn no_prediction_or_ambiguous_candidates_create_nothing() {
    let (tmp, registry) = fixture().await;
    let empty = AgentRegistry::new(registry.agents_dir().to_owned());
    for reg in [None, Some(&empty)] {
        assert_eq!(resolve_landing(tmp.path(), "line", "U42", None, None, "sender", reg).await.unwrap_err(), OutboundSkip::NoLanding);
    }
    assert_eq!(resolve_landing(tmp.path(), "discord", "123", None, None, "sender", Some(&registry)).await.unwrap_err(), OutboundSkip::NoLanding);
    assert_eq!(count(tmp.path(), "sessions"), 0);
    seed(tmp.path(), "discord:123", "main").await;
    let one = resolve_landing(tmp.path(), "discord", "123", None, None, "sender", None).await.unwrap();
    assert_eq!(one.session, "discord:123");
    seed(tmp.path(), "discord:thread:123", "main").await;
    assert_eq!(resolve_landing(tmp.path(), "discord", "123", None, None, "sender", None).await.unwrap_err(), OutboundSkip::NoLanding);
}

#[tokio::test]
async fn unreadable_identity_or_bucket_owner_mismatch_refuses() {
    let (tmp, registry) = fixture().await;
    std::fs::write(tmp.path().join("users.db"), b"corrupt").unwrap();
    assert_eq!(resolve_landing(tmp.path(), "googlechat", "spaces/A", None, None, "sender", Some(&registry)).await.unwrap_err(), OutboundSkip::NoLanding);
    assert_eq!(count(tmp.path(), "sessions"), 0);
    seed(tmp.path(), "line:U42#agent:avatar", "other").await;
    assert_eq!(resolve_landing(tmp.path(), "line", "U42", None, Some("avatar"), "sender", Some(&registry)).await.unwrap_err(), OutboundSkip::NoLanding);
}

#[tokio::test]
async fn googlechat_requires_unique_dm_principal_and_preserves_thread_key() {
    let (tmp, registry) = fixture().await;
    let users = bind_member(tmp.path(), "googlechat", "users/42", true);
    let base = resolve_landing(tmp.path(), "googlechat", "spaces/A", None, None, "sender", Some(&registry)).await.unwrap();
    assert_eq!(base.session, "googlechat:spaces/A");
    // Production keys DM observations by the receiving service-account email.
    for account in ["shared@ledger-test.iam.gserviceaccount.com", "other@ledger-test.iam.gserviceaccount.com"] {
        users.record_googlechat_dm(account, "spaces/A", "users/42").unwrap();
    }
    for thread in [None, Some("spaces/A/threads/one")] {
        let landing = resolve_landing(tmp.path(), "googlechat", "spaces/A", thread, None, "sender", Some(&registry)).await.unwrap();
        let expected = if thread.is_some() { "googlechat:spaces/A:thread:spaces/A/threads/one#agent:avatar" }
            else { "googlechat:spaces/A#agent:avatar" };
        assert_eq!(landing.session, expected);
        assert_eq!(landing.owner, "avatar");
    }
    assert_eq!(resolve_landing(tmp.path(), "googlechat", "spaces/A", Some("spaces/B/threads/one"), None, "sender", Some(&registry)).await.unwrap_err(), OutboundSkip::NoLanding);
}

#[tokio::test]
async fn googlechat_ambiguous_space_never_creates_or_writes_a_session() {
    let (tmp, registry) = fixture().await;
    let users = bind_member(tmp.path(), "googlechat", "users/42", true);
    let other = users.create_user("other@ledger.test", "Other", "OtherPass-12345",
        duduclaw_auth::UserRole::Employee).unwrap();
    users.bind_channel_identity(&other.id, "googlechat", "users/99", true).unwrap();
    users.record_googlechat_dm("shared@ledger-test.iam.gserviceaccount.com", "spaces/A", "users/42").unwrap();
    users.record_googlechat_dm("other@ledger-test.iam.gserviceaccount.com", "spaces/A", "users/99").unwrap();
    for existing_base in [false, true] {
        if existing_base { seed(tmp.path(), "googlechat:spaces/A", "main").await; }
        for thread in [None, Some("spaces/A/threads/one")] {
            assert_eq!(resolve_landing(tmp.path(), "googlechat", "spaces/A", thread, None, "sender", Some(&registry))
                .await.unwrap_err(), OutboundSkip::NoLanding);
        }
        assert_eq!(count(tmp.path(), "sessions"), if existing_base { 1 } else { 0 });
        assert_eq!(count(tmp.path(), "session_messages"), 0);
    }
    // Invalidating one binding cannot conceal conflicting authenticated evidence.
    users.bind_channel_identity(&other.id, "googlechat", "users/99", false).unwrap();
    assert_eq!(resolve_landing(tmp.path(), "googlechat", "spaces/A", None, None, "sender", Some(&registry))
        .await.unwrap_err(), OutboundSkip::NoLanding);
}

#[tokio::test]
async fn stuck_clear_is_not_repaired_or_replaced_by_a_notice() {
    let (tmp, registry) = fixture().await;
    seed(tmp.path(), "line:U42", "main").await;
    db(tmp.path()).execute("UPDATE sessions SET archived_at='2000-01-01', archive_reason='user'", []).unwrap();
    assert_eq!(resolve_landing(tmp.path(), "line", "U42", None, None, "sender", Some(&registry)).await.unwrap_err(), OutboundSkip::Cleared);
    assert_eq!(count(tmp.path(), "sessions"), 1);
    assert_eq!(count(tmp.path(), "session_messages"), 0);
}

#[tokio::test]
async fn late_write_after_clear_purge_or_generation_change_never_revives_history() {
    for action in ["DELETE FROM sessions", "UPDATE sessions SET created_at='new-generation'",
        "UPDATE sessions SET archived_at='2000-01-01', archive_reason='user'"]
    {
        let (tmp, registry) = fixture().await;
        seed(tmp.path(), "line:U42", "main").await;
        let landing = resolve_landing(tmp.path(), "line", "U42", None, None, "sender", Some(&registry)).await.unwrap();
        db(tmp.path()).execute(action, []).unwrap();
        assert_eq!(record_outbound(tmp.path(), &landing, &notice()).await.unwrap_err(), OutboundSkip::Cleared);
        assert_eq!(count(tmp.path(), "session_messages"), 0);
    }
}

#[tokio::test]
async fn disabled_before_resolution_or_after_delivery_never_writes() {
    let (tmp, registry) = fixture().await;
    let landing = resolve_landing(tmp.path(), "line", "U42", None, None, "sender", Some(&registry)).await.unwrap();
    std::fs::write(tmp.path().join("config.toml"), "[channels]\nrecord_outbound_notices=false\n").unwrap();
    assert_eq!(record_outbound(tmp.path(), &landing, &notice()).await.unwrap_err(), OutboundSkip::Disabled);
    assert_eq!(resolve_landing(tmp.path(), "line", "U99", None, None, "sender", Some(&registry)).await.unwrap_err(), OutboundSkip::Disabled);
    assert_eq!(count(tmp.path(), "sessions"), 0);
    assert_eq!(count(tmp.path(), "session_messages"), 0);
}

#[tokio::test]
async fn notice_activity_receipts_and_unarchive_commit_together() {
    let (tmp, registry) = fixture().await;
    seed(tmp.path(), "line:U42", "main").await;
    let landing = resolve_landing(tmp.path(), "line", "U42", None, None, "sender", Some(&registry)).await.unwrap();
    db(tmp.path()).execute("UPDATE sessions SET last_active='old', total_tokens=7, archived_at='old', archive_reason='retention'", []).unwrap();
    let mut sent = notice();
    sent.platform_ids = vec!["first".into(), "second".into()];
    let id = record_outbound(tmp.path(), &landing, &sent).await.unwrap().unwrap();
    let row: (String, String, i64, i64, Option<String>, Option<String>, String, i64) = db(tmp.path()).query_row(
        "SELECT m.timestamp, s.last_active, m.tokens, s.total_tokens, s.archived_at, s.archive_reason, m.notice_kind, m.hidden
         FROM sessions s JOIN session_messages m ON m.session_id=s.id WHERE m.id=?1", [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?))).unwrap();
    assert_eq!(row.0, row.1);
    assert_eq!(row.3, row.2 + 7);
    assert_eq!((row.4, row.5, row.6.as_str(), row.7), (None, None, "employee_notice", 0));
    assert_eq!(db(tmp.path()).query_row("SELECT count(*) FROM message_session_map WHERE session_message_id=?1 AND direction='out' AND conversation='line:U42'", [id], |r| r.get::<_, i64>(0)).unwrap(), 2);
}

#[tokio::test]
async fn update_or_receipt_failure_rolls_back_message_and_activity() {
    for receipt_failure in [false, true] {
        let (tmp, registry) = fixture().await;
        seed(tmp.path(), "line:U42", "main").await;
        let landing = resolve_landing(tmp.path(), "line", "U42", None, None, "sender", Some(&registry)).await.unwrap();
        let conn = db(tmp.path());
        conn.execute("UPDATE sessions SET last_active='old', total_tokens=0", []).unwrap();
        let mut sent = notice();
        if receipt_failure {
            conn.execute("INSERT INTO message_session_map(channel,message_id,session_id,created_at) VALUES ('line','collision','other','old')", []).unwrap();
            sent.platform_ids = vec!["new".into(), "collision".into()];
        } else {
            conn.execute_batch("CREATE TRIGGER reject_activity BEFORE UPDATE ON sessions BEGIN SELECT RAISE(ABORT, 'test'); END;").unwrap();
        }
        assert_eq!(record_outbound(tmp.path(), &landing, &sent).await.unwrap_err(), OutboundSkip::Db);
        assert_eq!(count(tmp.path(), "session_messages"), 0);
        assert_eq!(conn.query_row("SELECT last_active FROM sessions", [], |r| r.get::<_, String>(0)).unwrap(), "old");
        assert_eq!(conn.query_row("SELECT total_tokens FROM sessions", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        assert_eq!(count(tmp.path(), "message_session_map"), if receipt_failure { 1 } else { 0 });
    }
}

#[tokio::test]
async fn redaction_uses_landing_owner_and_failure_persists_only_placeholder() {
    for fail in [false, true] {
        let (tmp, registry) = fixture().await;
        let landing = resolve_landing(tmp.path(), "line", "U42", None, Some("avatar"), "sender", Some(&registry)).await.unwrap();
        let config = toml::from_str("enabled=true\nprofiles=[\"general\"]\n").unwrap();
        let manager = Arc::new(duduclaw_redaction::RedactionManager::open(config,
            duduclaw_redaction::ManagerPaths::under_home(tmp.path())).unwrap());
        if fail {
            let keys = tmp.path().join("redaction/keys");
            std::fs::create_dir_all(&keys).unwrap();
            std::fs::write(keys.join("avatar.key"), b"short").unwrap();
        }
        let mut sent = notice();
        sent.text = "請寄給 alice@example.com 謝謝".into();
        sent.name = "alice@example.com".into();
        let id = super::write::record_with(tmp.path(), &landing, &sent, crate::redaction_sources::RedactionState::Active(manager.clone())).await.unwrap().unwrap();
        let stored: String = db(tmp.path()).query_row("SELECT content FROM session_messages WHERE id=?1", [id], |r| r.get(0)).unwrap();
        assert!(!stored.contains("alice@example.com"));
        let body = crate::session_notice::strip_envelope(&stored);
        if fail {
            assert_eq!(body, crate::redaction_sources::OUTBOUND_NOTICE_WITHHELD);
            assert_eq!(crate::session_notice::notice_name(&stored), None);
        } else {
            assert_eq!(crate::redaction_sources::restore_for_user(Some(&manager), "avatar", Some(&landing.session), body),
                format!("〔由 sender 送出〕\n{}", sent.text));
        }
    }
}

#[test]
fn candidate_buckets_preserve_order_and_filter_invalid_agent_ids() {
    assert_eq!(with_agent_buckets(vec!["telegram:42".into()], ["avatar", "bad#agent:x", "main"].into_iter()),
        vec!["telegram:42#agent:avatar", "telegram:42#agent:main", "telegram:42"]);
}

#[test]
fn counters_have_only_closed_reason_labels() {
    let metrics = render_metrics();
    assert!(metrics.contains("outbound_notice_recorded_total "));
    for reason in ["no_landing", "cleared", "redaction_failed", "disabled", "db"] {
        assert!(metrics.contains(&format!("outbound_notice_skipped_total{{reason=\"{reason}\"}} ")));
    }
}

#[test]
fn candidate_session_ids_discord_returns_both_forms() {
    let ids = candidate_session_ids("discord", "9876", None);
    assert_eq!(ids[0], "discord:thread:9876");
    assert_eq!(ids[1], "discord:9876");
}

#[test]
fn candidate_session_ids_telegram_with_thread() {
    let ids = candidate_session_ids("telegram", "42", Some("7"));
    assert_eq!(ids, vec!["telegram:42:7".to_string()]);
}

#[test]
fn candidate_session_ids_slack_with_ts() {
    let ids = candidate_session_ids("slack", "C123", Some("1700000.0001"));
    assert_eq!(ids, vec!["slack:C123:1700000.0001".to_string()]);
}

#[tokio::test]
async fn takeover_at_resolution_or_before_recording_refuses() {
    let (tmp, registry) = fixture().await;
    assert_eq!(resolve_landing(tmp.path(), "telegram", "42", None, None, "sender", Some(&registry)).await.unwrap_err(), OutboundSkip::NoLanding);

    // Exercise the append boundary with the shape of an old snapshot.
    let mut landing = resolve_landing(tmp.path(), "line", "U42", None, Some("main"), "sender", Some(&registry)).await.unwrap();
    landing.channel = "telegram".into();
    landing.chat_id = "42".into();
    landing.conversation = "telegram:42".into();
    landing.session = "telegram:42".into();
    duduclaw_core::takeover_state::begin(tmp.path(), &duduclaw_core::takeover_state::BeginRequest {
        conversation: "telegram:42".into(), agent_id: "main".into(),
        holder_user_id: "99".into(), holder_display: "Manager".into(),
    }, &duduclaw_core::takeover_state::TakeoverConfig::default(), chrono::Utc::now()).unwrap();
    assert_eq!(record_outbound(tmp.path(), &landing, &notice()).await.unwrap_err(), OutboundSkip::NoLanding);
    assert_eq!(resolve_landing(tmp.path(), "telegram", "42", None, None, "sender", Some(&registry)).await.unwrap_err(), OutboundSkip::NoLanding);
    assert_eq!(count(tmp.path(), "sessions"), 0);
    assert_eq!(count(tmp.path(), "session_messages"), 0);
    assert_eq!(count(tmp.path(), "message_session_map"), 0);
}

#[tokio::test]
async fn line_legacy_notice_still_records_history() {
    let (tmp, _) = fixture().await;
    seed(tmp.path(), "line:U42", "main").await;
    let landing = resolve_landing(tmp.path(), "line", "U42", None, None, "sender", None).await.unwrap();
    let id = record_outbound(tmp.path(), &landing, &notice()).await.unwrap().unwrap();
    let session: String = db(tmp.path()).query_row(
        "SELECT session_id FROM session_messages WHERE id=?1", [id], |row| row.get(0),
    ).unwrap();
    assert_eq!(session, "line:U42");
    assert_eq!(count(tmp.path(), "session_messages"), 1);
}

#[tokio::test]
async fn fresh_home_can_create_an_own_bot_bucket_without_registry() {
    let tmp = tempfile::tempdir().unwrap();
    let landing = resolve_landing(tmp.path(), "line", "U42", None, Some("avatar"), "avatar", None).await.unwrap();
    assert_eq!(landing.owner, "avatar");
    record_outbound(tmp.path(), &landing, &notice()).await.unwrap();
    assert_eq!(count(tmp.path(), "session_messages"), 1);
}

#[tokio::test]
async fn existing_base_without_registry_retains_actual_owner() {
    let (tmp, _) = fixture().await;
    seed(tmp.path(), "line:U42", "existing-owner").await;
    let landing = resolve_landing(tmp.path(), "line", "U42", None, None, "sender", None).await.unwrap();
    assert_eq!(landing.owner, "existing-owner");
}

#[tokio::test]
async fn transport_keys_follow_inbound_routes_and_reject_unknown_dm_destinations() {
    let (tmp, registry) = fixture().await;
    for (channel, chat, thread, expected) in [
        ("slack", "U123", Some("123.456"), "slack:U123"),
        ("slack", "C123", Some("123.456"), "slack:group:C123"),
        ("discord", "123", Some("456"), "discord:thread:456"),
        ("teams", "19:conversation", None, "teams:19:conversation"),
    ] {
        let landing = resolve_landing(tmp.path(), channel, chat, thread, None, "sender", Some(&registry)).await.unwrap();
        assert_eq!(landing.session, expected);
    }
    for (channel, chat) in [("slack", "D123"), ("webchat", "42"), ("line", "U42#agent:other"), ("line", "U42#cleared:old")] {
        assert_eq!(resolve_landing(tmp.path(), channel, chat, None, None, "sender", Some(&registry)).await.unwrap_err(), OutboundSkip::NoLanding);
    }
}

#[tokio::test]
async fn new_ambiguity_after_resolution_refuses_the_late_append() {
    let (tmp, _) = fixture().await;
    seed(tmp.path(), "discord:123", "main").await;
    let landing = resolve_landing(tmp.path(), "discord", "123", None, None, "sender", None).await.unwrap();
    seed(tmp.path(), "discord:thread:123", "main").await;
    assert_eq!(record_outbound(tmp.path(), &landing, &notice()).await.unwrap_err(), OutboundSkip::NoLanding);
    assert_eq!(count(tmp.path(), "session_messages"), 0);
}

#[tokio::test]
async fn failed_send_does_not_create_or_stamp_channel_session() {
    let (tmp, registry) = fixture().await;
    for existing in [false, true] {
        if existing {
            seed(tmp.path(), "line:U42", "main").await;
            db(tmp.path()).execute("UPDATE sessions SET origin_kind=NULL, origin_at=NULL", []).unwrap();
        }
        let landing = Box::pin(resolve_landing(tmp.path(), "line", "U42", None, None,
            "sender", Some(&registry))).await.unwrap();
        assert_eq!(count(tmp.path(), "sessions"), i64::from(existing));
        let result = Box::pin(delivery::record_delivery(tmp.path(), Some(&landing), "line",
            NoticeKind::ScheduledResult, "cron", "daily",
            async { Err::<String, _>("send failed") })).await;
        assert_eq!(result, Err("send failed"));
        assert_eq!(count(tmp.path(), "sessions"), i64::from(existing));
        assert_eq!(count(tmp.path(), "session_messages"), 0);
        if existing {
            let origin: Option<String> = db(tmp.path()).query_row(
                "SELECT origin_kind FROM sessions WHERE id='line:U42'", [], |r| r.get(0)).unwrap();
            assert_eq!(origin, None, "failed send must not stamp legacy rows");
        }
    }
}

#[tokio::test]
async fn newly_created_session_after_resolution_refuses_late_append() {
    let (tmp, registry) = fixture().await;
    let landing = Box::pin(resolve_landing(tmp.path(), "line", "U42", None, None,
        "sender", Some(&registry))).await.unwrap();
    seed(tmp.path(), "line:U42", "main").await;
    assert_eq!(record_outbound(tmp.path(), &landing, &notice()).await.unwrap_err(), OutboundSkip::Cleared);
    assert_eq!(count(tmp.path(), "session_messages"), 0);
}

#[tokio::test]
async fn failed_append_rolls_back_lazy_channel_session_creation() {
    let (tmp, registry) = fixture().await;
    let landing = Box::pin(resolve_landing(tmp.path(), "line", "U42", None, None,
        "sender", Some(&registry))).await.unwrap();
    db(tmp.path()).execute_batch("CREATE TRIGGER reject_notice BEFORE INSERT ON session_messages
        BEGIN SELECT RAISE(ABORT, 'test'); END;").unwrap();
    assert_eq!(record_outbound(tmp.path(), &landing, &notice()).await.unwrap_err(), OutboundSkip::Db);
    assert_eq!(count(tmp.path(), "sessions"), 0);
    assert_eq!(count(tmp.path(), "session_messages"), 0);
}

#[tokio::test]
async fn n1sec_member_binding_avatar_and_acl_changes_refuse_late_record() {
    for change in ["rebind", "avatar", "revoke", "aba", "generation"] {
        let (tmp, registry) = fixture().await;
        let (channel, principal, chat) = ("googlechat", "users/42", "spaces/A");
        let users = bind_googlechat_member(tmp.path());
        let account = users.find_verified_user_id_by_channel(channel, principal).unwrap().unwrap();
        let landing = resolve_landing(tmp.path(), channel, chat, None, None, "sender", Some(&registry)).await.unwrap();
        match change {
            "rebind" => {
                let other = users.create_user("other@ledger.test", "Other", "OtherPass-12345", duduclaw_auth::UserRole::Admin).unwrap();
                users.bind_agent(&other.id, "main", duduclaw_auth::AccessLevel::Owner).unwrap();
                users.set_avatar_as(&other.id, &other.id, Some("main")).unwrap();
                users.unbind_channel_identity(channel, principal).unwrap();
                users.bind_channel_identity(&other.id, channel, principal, true).unwrap();
            },
            "avatar" => {
                users.bind_agent(&account, "main", duduclaw_auth::AccessLevel::Owner).unwrap();
                users.set_avatar_as(&account, &account, Some("main")).unwrap();
            },
            "revoke" => users.bind_channel_identity(&account, channel, principal, false).unwrap(),
            "aba" => {
                users.bind_channel_identity(&account, channel, principal, false).unwrap();
                users.bind_channel_identity(&account, channel, principal, true).unwrap();
            },
            "generation" => {
                Connection::open(tmp.path().join("users.db")).unwrap().execute(
                    "UPDATE auth_meta SET value=value+1 WHERE key='acl_generation'", []).unwrap();
            },
            _ => unreachable!(),
        }
        assert_eq!(record_outbound(tmp.path(), &landing, &notice()).await.unwrap_err(),
            OutboundSkip::NoLanding, "{channel}: {change}");
        assert_eq!(count(tmp.path(), "session_messages"), 0);
        assert_eq!(count(tmp.path(), "sessions"), 0);
    }
}

#[tokio::test]
async fn n1sec_binding_changed_during_successful_send_keeps_send_result() {
    let (tmp, registry) = fixture().await;
    let users = bind_member(tmp.path(), "googlechat", "users/42", true);
    users.record_googlechat_dm("shared@ledger.test", "spaces/A", "users/42").unwrap();
    let landing = resolve_landing(tmp.path(), "googlechat", "spaces/A", None, None, "sender", Some(&registry)).await.unwrap();
    let account = users.find_verified_user_id_by_channel("googlechat", "users/42").unwrap().unwrap();
    let result = delivery::record_delivery(tmp.path(), Some(&landing), "googlechat", NoticeKind::Reminder,
        "reminder", "", async {
            users.bind_channel_identity(&account, "googlechat", "users/42", false).unwrap();
            Ok::<_, &'static str>("successfully delivered".to_owned())
        }).await;
    assert_eq!(result, Ok(()));
    assert_eq!(count(tmp.path(), "session_messages"), 0);
}

#[tokio::test]
async fn n1sec_round2_member_fence_precedes_sessions_transaction_and_survives_until_commit() {
    for existing_users in [false, true] {
        let (tmp, registry) = fixture().await;
        if existing_users { duduclaw_auth::UserDb::new(&tmp.path().join("users.db")).unwrap(); }
        let landing = resolve_landing(tmp.path(), "googlechat", "spaces/A", None, None,
            "sender", Some(&registry)).await.unwrap();
        let assert_fenced = || {
            if existing_users {
                let users = Connection::open(tmp.path().join("users.db")).unwrap();
                users.busy_timeout(std::time::Duration::ZERO).unwrap();
                assert_eq!(users.execute_batch("BEGIN IMMEDIATE").unwrap_err().sqlite_error_code(),
                    Some(rusqlite::ErrorCode::DatabaseBusy));
            } else {
                assert!(duduclaw_core::agent_seats::SeatAdmission::try_acquire(tmp.path())
                    .unwrap().is_none(), "auth's database-creation lock must be held");
                assert!(!tmp.path().join("users.db").exists());
            }
        };
        super::write::append_inner(tmp.path(), &landing, &notice(),
            &crate::redaction_sources::current(tmp.path()), || {
                assert_fenced();
                // At the final route check the auth fence is already held,
                // but sessions.db is still writable: users -> sessions order.
                let sessions = db(tmp.path());
                sessions.busy_timeout(std::time::Duration::ZERO).unwrap();
                sessions.execute_batch("BEGIN IMMEDIATE; ROLLBACK;").unwrap();
            }, || {
                assert_fenced();
                let sessions = db(tmp.path());
                sessions.busy_timeout(std::time::Duration::ZERO).unwrap();
                assert_eq!(sessions.execute_batch("BEGIN IMMEDIATE").unwrap_err().sqlite_error_code(),
                    Some(rusqlite::ErrorCode::DatabaseBusy));
                assert_eq!(count(tmp.path(), "session_messages"), 0, "not committed yet");
            }).unwrap();
        assert_eq!(count(tmp.path(), "session_messages"), 1);
        // Both fences are released after commit, not leaked by the append.
        if existing_users {
            Connection::open(tmp.path().join("users.db")).unwrap()
                .execute_batch("BEGIN IMMEDIATE; ROLLBACK;").unwrap();
        } else {
            assert!(duduclaw_core::agent_seats::SeatAdmission::try_acquire(tmp.path()).unwrap().is_some());
        }
    }
}

#[tokio::test]
async fn n1sec_round2_missing_users_db_binding_cannot_overtake_session_commit() {
    let (tmp, registry) = fixture().await;
    let landing = resolve_landing(tmp.path(), "googlechat", "spaces/A", None, None,
        "sender", Some(&registry)).await.unwrap();
    assert!(!tmp.path().join("users.db").exists(), "resolve captured the absent store");
    let (blocked_tx, blocked_rx) = std::sync::mpsc::channel();
    let (bound_tx, bound_rx) = std::sync::mpsc::channel();
    let worker = std::cell::RefCell::new(None);
    super::write::append_inner(tmp.path(), &landing, &notice(),
        &crate::redaction_sources::current(tmp.path()), || {
            // Start a real auth creator AFTER the last member_route check.
            let home = tmp.path().to_owned();
            *worker.borrow_mut() = Some(std::thread::spawn(move || {
                assert!(duduclaw_core::agent_seats::SeatAdmission::try_acquire(&home).unwrap().is_none());
                blocked_tx.send(()).unwrap();
                let _users = bind_googlechat_member(&home);
                assert_eq!(count(&home, "session_messages"), 1,
                    "the binding may only be published after the session commit");
                bound_tx.send(()).unwrap();
            }));
            blocked_rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        }, || {
            assert!(!tmp.path().join("users.db").exists(), "creation raced the session commit");
            assert_eq!(count(tmp.path(), "session_messages"), 0);
            assert_eq!(bound_rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty));
        }).unwrap();
    worker.into_inner().unwrap().join().unwrap();
    bound_rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    // Once the binding exists the old base route is stale and receives no
    // further record. The one earlier row linearized BEFORE the binding.
    assert_eq!(record_outbound(tmp.path(), &landing, &notice()).await.unwrap_err(), OutboundSkip::NoLanding);
    assert_eq!(count(tmp.path(), "session_messages"), 1);
}

#[tokio::test]
async fn n1sec_new_member_binding_invalidates_pre_send_base_route() {
    let (tmp, registry) = fixture().await;
    let landing = resolve_landing(tmp.path(), "googlechat", "spaces/A", None, None, "sender", Some(&registry)).await.unwrap();
    let _users = bind_googlechat_member(tmp.path());
    assert_eq!(record_outbound(tmp.path(), &landing, &notice()).await.unwrap_err(), OutboundSkip::NoLanding);
    assert_eq!(count(tmp.path(), "session_messages"), 0);
}

#[tokio::test]
async fn n1sec_channel_notice_boot_and_hot_reload_poison_persist_only_placeholder() {
    for hot_reload in [false, true] {
        let (tmp, registry) = fixture().await;
        let landing = resolve_landing(tmp.path(), "line", "U42", None, Some("avatar"), "sender", Some(&registry)).await.unwrap();
        if hot_reload {
            let handler = crate::handlers::MethodHandler::new(tmp.path().to_owned()).await;
            handler.swap_redaction_manager(None).await;
            let table = toml::from_str("[redaction]\nenabled=true\nprofiles=['no_such_profile']\n").unwrap();
            assert!(!handler.apply_redaction_hot_reload(&table).await.0);
        } else {
            std::fs::write(tmp.path().join("config.toml"), "[redaction]\nenabled=true\nprofiles=['no_such_profile']\n").unwrap();
        }
        let mut sent = notice();
        sent.text = "alice@example.com".into();
        sent.name = "alice@example.com".into();
        let id = record_outbound(tmp.path(), &landing, &sent).await.unwrap().unwrap();
        let stored: String = db(tmp.path()).query_row("SELECT content FROM session_messages WHERE id=?1", [id], |r| r.get(0)).unwrap();
        assert_eq!(crate::session_notice::strip_envelope(&stored), crate::redaction_sources::OUTBOUND_NOTICE_WITHHELD);
        assert!(!stored.contains("alice@example.com"));
        assert_eq!(crate::session_notice::notice_name(&stored), None);
    }
}
