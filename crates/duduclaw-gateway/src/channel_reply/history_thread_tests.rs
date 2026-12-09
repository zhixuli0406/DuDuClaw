use super::*;
use crate::session::SessionManager;
use crate::session_origin::{OriginKind, SessionOrigin};
use duduclaw_auth::{UserDb, UserRole};
use rusqlite::{Connection, params};

const SID: &str = "telegram:123#agent:sales";
const SINCE: &str = "2026-12-01T00:00:00+00:00";

struct Fixture {
    home: tempfile::TempDir,
    sessions: SessionManager,
    users: UserDb,
    user: String,
    anchor: String,
}

impl Fixture {
    async fn new() -> Self {
        let home = crate::fs_safe::private_test_home().unwrap();
        std::fs::write(home.path().join("config.toml"), "[people]\n").unwrap();
        crate::redaction_sources::set_current(home.path(), crate::redaction_sources::RedactionState::Disabled);
        let users = UserDb::new(&home.path().join("users.db")).unwrap();
        let user = users.create_user("thread@test.invalid", "Member", "Test-Password-12345", UserRole::Employee).unwrap().id;
        users.bind_channel_identity(&user, "telegram", "123", true).unwrap();
        Connection::open(home.path().join("users.db")).unwrap().execute(
            "UPDATE channel_identities SET verified_at=?1",
            [chrono::DateTime::parse_from_rfc3339(SINCE).unwrap().timestamp_micros()]).unwrap();
        let sessions = SessionManager::new(&home.path().join("sessions.db")).unwrap();
        let row = sessions.get_or_create_with_origin(SID, "sales", &SessionOrigin::of_kind(OriginKind::Channel)).await.unwrap();
        let id = sessions.append_message_with_id(SID, "user", "linked", 1).await.unwrap();
        crate::member_thread::record_turn(home.path(), &sessions, SID, "sales", "123", id, Some(&row.created_at)).await;
        let live = users.live_user_context(&user).unwrap().unwrap();
        let anchor = crate::member_thread::read(home.path(), &sessions, &live, "sales").await.unwrap().unwrap().thread.anchor_session;
        sessions.acquire().await.execute("UPDATE member_threads SET created_at=?1", [SINCE]).unwrap();
        sessions.acquire().await.execute("DELETE FROM session_messages", []).unwrap();
        Self { home, sessions, users, user, anchor }
    }

    async fn row(&self, session: &str, role: &str, text: &str, at: &str) -> i64 {
        let id = self.sessions.append_message_with_id(session, role, text, 1).await.unwrap();
        self.sessions.acquire().await.execute("UPDATE session_messages SET timestamp=?2 WHERE id=?1", params![id, at]).unwrap();
        id
    }

    async fn merge(&self, session: &str, sender: &str) -> (ThreadMerge, Vec<ConversationTurn>) {
        let snapshot = self.sessions.history_snapshot(session).await.unwrap();
        let (_, local) = crate::session_summarizer::session_history(session, &snapshot.messages,
            &snapshot.rolling_summary, snapshot.summarized_through_turn);
        let merge = crate::ccr_runtime::AUTHENTICATED_WEBCHAT_PRINCIPAL.scope(self.user.clone(),
            thread_history(self.home.path(), &self.sessions, session, "sales", sender, &snapshot, &local)).await;
        (merge, local)
    }
}

#[tokio::test]
async fn no_thread_history_is_byte_identical() {
    let f = Fixture::new().await;
    for session in ["telegram:-123#agent:sales", "telegram:999#agent:sales"] {
        f.sessions.get_or_create_with_origin(session, "sales", &SessionOrigin::of_kind(OriginKind::Channel)).await.unwrap();
        f.row(session, "user", "舊內容 <tag> &", SINCE).await;
        f.row(session, "user", "current", SINCE).await;
        let (merge, local) = f.merge(session, "123").await;
        assert!(merge.history.is_none());
        assert!(!merge.foreign_since(0));
        assert_eq!(format_history_as_prompt(merge.history.as_deref().unwrap_or(&local), "current"),
            format_history_as_prompt(&local, "current"));
    }
}

#[tokio::test]
async fn thread_turns_interleaved_by_time_within_cap() {
    let f = Fixture::new().await;
    f.row(&f.anchor, "user", "local first", "2026-12-10T01:00:00Z").await;
    f.row(SID, "user", "foreign middle", "2026-12-10T02:00:00Z").await;
    f.row(&f.anchor, "assistant", "local last", "2026-12-10T03:00:00Z").await;
    f.row(&f.anchor, "user", "current", "2026-12-10T04:00:00Z").await;
    let rows = f.merge(&f.anchor, "ignored").await.0.history.unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].content, "local first");
    assert!(rows[1].content.contains("source=\"telegram\""));
    assert_eq!(rows[2].content, "local last");
    for render in [format_history_as_prompt, crate::runtime::format_history_as_prompt_uncapped] {
        assert!(render(&rows, "current").contains(crate::session_notice::THREAD_HISTORY_FRAME));
    }
    assert!(crate::runtime::native_history::build("system", &rows).system_prompt.contains(crate::session_notice::THREAD_HISTORY_FRAME));
    f.row(SID, "assistant", &"a".repeat(25_000), "2026-12-10T03:10:00Z").await;
    f.row(SID, "user", &"b".repeat(25_000), "2026-12-10T03:20:00Z").await;
    let rows = f.merge(&f.anchor, "ignored").await.0.history.unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].content.contains(&"b".repeat(25_000)));
    assert!(rows[0].content.ends_with("\n</thread_turn>"));
    f.row(SID, "assistant", &"字🙂".repeat(9000), "2026-12-10T03:30:00Z").await;
    let rows = f.merge(&f.anchor, "ignored").await.0.history.unwrap();
    assert!(rows.iter().map(|t| t.content.len()).sum::<usize>() <= crate::runtime::CONVERSATION_HISTORY_MAX_BYTES);
    assert!(rows.is_empty(), "an oversized newest turn is dropped whole");
}

#[tokio::test]
async fn foreign_turns_before_since_excluded() {
    let f = Fixture::new().await;
    f.row(SID, "user", "old private text", "2026-11-30T23:59:59.999999Z").await;
    f.row(SID, "assistant", "allowed", SINCE).await;
    let hidden = f.row(SID, "user", "hidden", SINCE).await;
    let undone = f.row(SID, "assistant", "undone", SINCE).await;
    f.sessions.acquire().await.execute("UPDATE session_messages SET hidden=1 WHERE id=?1", [hidden]).unwrap();
    f.sessions.acquire().await.execute("UPDATE session_messages SET undone_at=?2 WHERE id=?1", params![undone, SINCE]).unwrap();
    f.row(&f.anchor, "user", "current", "2026-12-10T04:00:00Z").await;
    let rows = f.merge(&f.anchor, "ignored").await.0.history.unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].content.contains("allowed"));
}

#[tokio::test]
async fn foreign_since_reported_for_native_resume() {
    let f = Fixture::new().await;
    let before = f.row(&f.anchor, "assistant", "previous reply", SINCE).await;
    let foreign = f.row(SID, "user", "new channel turn", SINCE).await;
    f.row(&f.anchor, "user", "current", SINCE).await;
    let merge = f.merge(&f.anchor, "ignored").await.0;
    assert!(merge.foreign_since(before));
    assert!(!merge.foreign_since(foreign));
}

#[tokio::test]
async fn thread_history_rechecks_links_and_current_sender() {
    let f = Fixture::new().await;
    f.row(SID, "assistant", "private", SINCE).await;
    f.row(&f.anchor, "user", "current", SINCE).await;
    assert!(f.merge(SID, "999").await.0.history.is_none());
    f.users.unbind_channel_identity("telegram", "123").unwrap();
    assert!(!f.merge(&f.anchor, "ignored").await.0.foreign_since(0));
    assert!(f.merge(SID, "123").await.0.history.is_none());
    let other = f.users.create_user("other@test.invalid", "Other", "Test-Password-12345", UserRole::Employee).unwrap();
    f.users.bind_channel_identity(&other.id, "telegram", "123", true).unwrap();
    assert!(!f.merge(&f.anchor, "ignored").await.0.foreign_since(0));
    assert!(f.merge(SID, "123").await.0.history.is_none());
}

#[tokio::test]
async fn thread_history_settings_and_authority_errors_fail_closed() {
    let f = Fixture::new().await;
    f.row(SID, "assistant", "private", SINCE).await;
    for config in ["[people]\nmember_threads=false", "[people]\nown_channel_history=false", "broken=["] {
        std::fs::write(f.home.path().join("config.toml"), config).unwrap();
        assert!(f.merge(&f.anchor, "ignored").await.0.history.is_none());
    }
    std::fs::write(f.home.path().join("config.toml"), "[people]\n").unwrap();
    Connection::open(f.home.path().join("users.db")).unwrap().execute_batch("DROP TABLE verified_googlechat_dms").unwrap();
    assert!(f.merge(&f.anchor, "ignored").await.0.history.is_none());
}

#[tokio::test]
async fn thread_history_rejects_group_other_member_and_other_agent_links() {
    let f = Fixture::new().await;
    let other = f.users.create_user("other@test.invalid", "Other", "Test-Password-12345", UserRole::Employee).unwrap();
    f.users.bind_channel_identity(&other.id, "telegram", "999", true).unwrap();
    for (sid, agent) in [("telegram:-123#agent:sales", "sales"),
        ("telegram:999#agent:sales", "sales"), ("telegram:123#agent:support", "support")] {
        f.sessions.get_or_create_with_origin(sid, agent, &SessionOrigin::of_kind(OriginKind::Channel)).await.unwrap();
        f.row(sid, "user", "must not cross", "2026-12-10T00:00:00Z").await;
        f.sessions.acquire().await.execute(
            "INSERT INTO member_thread_links(session_id,thread_id,channel,since,linked_at,last_verified_at)
             SELECT ?1,id,'telegram',?2,?2,?2 FROM member_threads WHERE anchor_session=?3",
            params![sid, SINCE, f.anchor]).unwrap();
    }
    f.row(SID, "user", "allowed", "2026-12-10T00:00:00Z").await;
    f.row(&f.anchor, "user", "current", "2026-12-10T01:00:00Z").await;
    let rows = f.merge(&f.anchor, "ignored").await.0.history.unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].content.contains("allowed"));
}

#[tokio::test]
async fn thread_history_requires_anchor_principal_and_preserves_separate_webchats() {
    let f = Fixture::new().await;
    f.row(SID, "user", "private", SINCE).await;
    let snapshot = f.sessions.history_snapshot(&f.anchor).await.unwrap();
    let read = || thread_history(f.home.path(), &f.sessions, &f.anchor, "sales", &f.user, &snapshot, &[]);
    assert!(read().await.history.is_none());
    assert!(crate::ccr_runtime::AUTHENTICATED_WEBCHAT_PRINCIPAL.scope("other-user".into(), read()).await.history.is_none());
    let separate = crate::webchat::compose_session_id(
        &format!("webchat:webchat:{}:tab", crate::webchat::webchat_owner_tag(&f.user)), Some("sales"), Some("separate"));
    f.sessions.get_or_create_with_origin(&separate, "sales", &SessionOrigin::webchat_user(&f.user)).await.unwrap();
    f.row(&separate, "user", "current", SINCE).await;
    assert!(f.merge(&separate, "ignored").await.0.history.is_none());
    f.row(&f.anchor, "assistant", "workbench answer", "2026-12-10T01:00:00Z").await;
    f.row(SID, "user", "current", "2026-12-10T02:00:00Z").await;
    let rows = f.merge(SID, "123").await.0.history.unwrap();
    assert!(rows.iter().any(|r| r.content.contains("source=\"webchat\"") && r.content.contains("workbench answer")));
    assert!(!rows.iter().any(|r| r.content.contains("source=\"telegram\"")), "asking surface is not imported twice");
}

#[tokio::test]
async fn thread_history_rechecks_authority_after_projection() {
    let f = Fixture::new().await;
    f.row(SID, "user", "private", SINCE).await;
    let result = crate::ccr_runtime::AUTHENTICATED_WEBCHAT_PRINCIPAL.scope(f.user.clone(),
        crate::member_thread::context::with_context(f.home.path(), &f.sessions, &f.anchor, "sales", "ignored", |rows| {
            assert_eq!(rows.len(), 1);
            f.users.unbind_channel_identity("telegram", "123").unwrap();
            Ok(rows)
        })).await;
    assert!(result.is_err());
}
