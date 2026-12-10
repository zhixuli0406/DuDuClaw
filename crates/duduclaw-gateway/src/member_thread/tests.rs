use super::*;
use crate::session_origin::OriginKind;
use duduclaw_auth::{UserDb, UserRole};

const SID: &str = "telegram:123#agent:sales";
const SINCE: &str = "2026-12-01T00:00:00+00:00";

struct Fixture {
    home: tempfile::TempDir,
    users: UserDb,
    sessions: SessionManager,
    user: UserContext,
    other: UserContext,
}

impl Fixture {
    async fn new() -> Self {
        let home = crate::fs_safe::private_test_home().unwrap();
        std::fs::write(home.path().join("config.toml"), "[people]\n").unwrap();
        let users = UserDb::new(&home.path().join("users.db")).unwrap();
        let user = users.create_user("thread@test.invalid", "Member", "Test-Password-12345", UserRole::Employee).unwrap();
        let other = users.create_user("other@test.invalid", "Other", "Test-Password-12345", UserRole::Employee).unwrap();
        users.bind_channel_identity(&user.id, "telegram", "123", true).unwrap();
        let conn = Connection::open(home.path().join("users.db")).unwrap();
        conn.execute("UPDATE channel_identities SET verified_at=?1",
            [chrono::DateTime::parse_from_rfc3339(SINCE).unwrap().timestamp_micros()]).unwrap();
        let user = users.live_user_context(&user.id).unwrap().unwrap();
        let other = users.live_user_context(&other.id).unwrap().unwrap();
        let sessions = SessionManager::new(&home.path().join("sessions.db")).unwrap();
        Self { home, users, sessions, user, other }
    }

    async fn message(&self, session: &str, agent: &str, origin: &SessionOrigin, role: &str) -> (i64, String) {
        let row = self.sessions.get_or_create_with_origin(session, agent, origin).await.unwrap();
        let message = self.sessions.append_message_with_id(session, role, "content", 1).await.unwrap();
        (message, row.created_at)
    }

    async fn inbound(&self, session: &str, sender: &str) {
        let (id, generation) = self.message(session, "sales", &SessionOrigin::of_kind(OriginKind::Channel), "user").await;
        record_inbound(self.home.path(), &self.sessions, session, "sales", sender, id, &generation, None).await.unwrap();
    }

    async fn read(&self) -> Option<ThreadSnapshot> {
        read(self.home.path(), &self.sessions, &self.user, "sales").await.unwrap()
    }

    async fn link_count(&self) -> i64 {
        let conn = store::open(&self.sessions).await.unwrap();
        conn.query_row("SELECT count(*) FROM member_thread_links", [], |r| r.get(0)).unwrap()
    }
}

#[tokio::test]
async fn link_created_only_for_own_channel() {
    let f = Fixture::new().await;
    f.inbound(SID, "123").await;
    let first = f.read().await.unwrap();
    assert_eq!(first.thread.user_id, f.user.user_id);
    assert_eq!(first.links.len(), 1);
    assert_eq!(first.links[0].since, SINCE);
    assert_eq!(first.links[0].channel, "telegram");
    assert_eq!(f.sessions.session_origin(SID).await.unwrap().unwrap().owner_user_id(), None);
    f.inbound(SID, "123").await;
    assert_eq!(first.thread, f.read().await.unwrap().thread);
    assert!(read(f.home.path(), &f.sessions, &f.other, "sales").await.unwrap().is_none());
    f.inbound("telegram:1234#agent:sales", "123").await;
    assert_eq!(f.link_count().await, 1);
    let forged = "telegram:123#agent:support";
    let (id, generation) = f.message(forged, "support", &SessionOrigin::unknown(), "user").await;
    record_inbound(f.home.path(), &f.sessions, forged, "support", "123", id, &generation, None).await.unwrap();
    assert_eq!(f.link_count().await, 1);
}

#[tokio::test]
async fn group_session_never_linked() {
    let f = Fixture::new().await;
    for (session, sender, channel) in [
        ("telegram:-100123#agent:sales", "123", "telegram"),
        ("line:C123#agent:sales", "U123", "line"),
        ("slack:group:C123#agent:sales", "U123", "slack"),
        ("googlechat:spaces/GROUP#agent:sales", "users/123", "googlechat"),
    ] {
        if channel != "telegram" {
            f.users.bind_channel_identity(&f.user.user_id, channel, sender, true).unwrap();
        }
        f.inbound(session, sender).await;
    }
    assert_eq!(f.link_count().await, 0);
    assert!(f.read().await.is_none());
}

#[tokio::test]
async fn unbound_sender_not_linked() {
    let f = Fixture::new().await;
    // A matching session name is insufficient; the actual sender must be bound.
    f.inbound(SID, "999").await;
    assert_eq!(f.link_count().await, 0);
    f.users.bind_channel_identity(&f.user.user_id, "line", "U123", false).unwrap();
    f.inbound("line:U123#agent:sales", "U123").await;
    assert_eq!(f.link_count().await, 0);
}

#[tokio::test]
async fn rebinding_invalidates_link() {
    let f = Fixture::new().await;
    f.inbound(SID, "123").await;
    f.users.unbind_channel_identity("telegram", "123").unwrap();
    assert!(f.read().await.unwrap().links.is_empty());
    assert_eq!(f.link_count().await, 0);
    assert!(presence(f.home.path(), &f.sessions, &f.user, "sales").await.unwrap().is_empty());
    f.users.bind_channel_identity(&f.other.user_id, "telegram", "123", true).unwrap();
    f.inbound(SID, "123").await;
    assert!(f.read().await.unwrap().links.is_empty());
    let reassigned = read(f.home.path(), &f.sessions, &f.other, "sales").await.unwrap().unwrap();
    assert_eq!(reassigned.links.len(), 1);
    assert_ne!(reassigned.links[0].since, SINCE);
    // Even re-verifying for the same member invalidates the old epoch.
    f.users.unbind_channel_identity("telegram", "123").unwrap();
    f.users.bind_channel_identity(&f.other.user_id, "telegram", "123", true).unwrap();
    sweep(f.home.path(), &f.sessions).await.unwrap();
    assert_eq!(f.link_count().await, 0);
}

#[tokio::test]
async fn users_db_error_skips_link() {
    let f = Fixture::new().await;
    let (id, generation) = f.message(SID, "sales", &SessionOrigin::of_kind(OriginKind::Channel), "user").await;
    let conn = Connection::open(f.home.path().join("users.db")).unwrap();
    conn.execute_batch("DROP TABLE verified_googlechat_dms;").unwrap();
    assert!(record_inbound(f.home.path(), &f.sessions, SID, "sales", "123", id, &generation, None).await.is_err());
    assert_eq!(f.link_count().await, 0);
    assert!(read(f.home.path(), &f.sessions, &f.user, "sales").await.is_err());
    assert!(presence(f.home.path(), &f.sessions, &f.user, "sales").await.is_err());
}

#[tokio::test]
async fn anchor_session_id_owned_by_user() {
    let f = Fixture::new().await;
    let thread = open(f.home.path(), &f.sessions, &f.user, "sales").await.unwrap();
    assert!(crate::webchat::owns_webchat_session(&thread.anchor_session, &crate::webchat::webchat_owner_tag(&f.user.user_id)));
    assert!(!crate::webchat::owns_webchat_session(&thread.anchor_session, &crate::webchat::webchat_owner_tag(&f.other.user_id)));
    assert_eq!(f.sessions.session_origin(&thread.anchor_session).await.unwrap(), Some(SessionOrigin::webchat_user(&f.user.user_id)));
    assert_eq!(thread, open(f.home.path(), &f.sessions, &f.user, "sales").await.unwrap());
    assert_ne!(thread.id, open(f.home.path(), &f.sessions, &f.user, "support").await.unwrap().id);
    // Correct id shape with a foreign stored owner must still fail closed.
    f.sessions.acquire().await.execute("UPDATE sessions SET owner_user_id=?2 WHERE id=?1",
        params![thread.anchor_session, f.other.user_id]).unwrap();
    assert!(read(f.home.path(), &f.sessions, &f.user, "sales").await.is_err());
    assert!(open(f.home.path(), &f.sessions, &f.user, "sales").await.is_err());
}

#[tokio::test]
async fn presence_updates_on_inbound_only() {
    let f = Fixture::new().await;
    f.inbound(SID, "123").await;
    let initial = presence(f.home.path(), &f.sessions, &f.user, "sales").await.unwrap();
    assert_eq!(initial.len(), 1);
    let (assistant, generation) = f.message(SID, "sales", &SessionOrigin::of_kind(OriginKind::Channel), "assistant").await;
    record_inbound(f.home.path(), &f.sessions, SID, "sales", "123", assistant, &generation, None).await.unwrap();
    f.read().await;
    sweep(f.home.path(), &f.sessions).await.unwrap();
    assert_eq!(initial, presence(f.home.path(), &f.sessions, &f.user, "sales").await.unwrap());
    let web = crate::webchat::compose_session_id(
        &format!("webchat:webchat:{}:tab", crate::webchat::webchat_owner_tag(&f.user.user_id)), Some("sales"), Some("separate"));
    let (id, generation) = f.message(&web, "sales", &SessionOrigin::webchat_user(&f.user.user_id), "user").await;
    // Neither a sender field nor another authenticated principal claims the row.
    record_inbound(f.home.path(), &f.sessions, &web, "sales", &f.user.user_id, id, &generation, None).await.unwrap();
    record_inbound(f.home.path(), &f.sessions, &web, "sales", &f.user.user_id, id, &generation, Some(&f.other.user_id)).await.unwrap();
    assert_eq!(initial, presence(f.home.path(), &f.sessions, &f.user, "sales").await.unwrap());
    crate::ccr_runtime::AUTHENTICATED_WEBCHAT_PRINCIPAL.scope(f.user.user_id.clone(),
        record_turn(f.home.path(), &f.sessions, &web, "sales", &f.user.user_id, id, Some(&generation))).await;
    assert_eq!(presence(f.home.path(), &f.sessions, &f.user, "sales").await.unwrap().len(), 2);
    assert_eq!(f.read().await.unwrap().links.len(), 1);
    assert_eq!(f.link_count().await, 1);
    // Replaying the same accepted message never changes its timestamp.
    let before = presence(f.home.path(), &f.sessions, &f.user, "sales").await.unwrap();
    record_inbound(f.home.path(), &f.sessions, &web, "sales", "ignored", id, &generation, Some(&f.user.user_id)).await.unwrap();
    assert_eq!(before, presence(f.home.path(), &f.sessions, &f.user, "sales").await.unwrap());
    let (id, _) = f.message(&web, "sales", &SessionOrigin::webchat_user(&f.user.user_id), "user").await;
    record_inbound(f.home.path(), &f.sessions, &web, "sales", "ignored", id, "stale-generation", Some(&f.user.user_id)).await.unwrap();
    assert_eq!(before, presence(f.home.path(), &f.sessions, &f.user, "sales").await.unwrap());
}

#[tokio::test]
async fn settings_default_on_and_fail_closed() {
    let f = Fixture::new().await;
    let config = f.home.path().join("config.toml");
    for (raw, enabled) in [("", true), ("[people]", true),
        ("[people]\nmember_threads=true", true),
        ("[people]\nmember_threads=false", false),
        ("[people]\nmember_threads=1", false),
        ("[people]\nmember_threads=[]", false),
        ("[people]\nmember_threads={}", false),
        ("[people]\nown_channel_history=false", false),
        ("[people]\nmember_threads='true'", false),
        ("[people]\nmember_threads=true\nown_channel_history='true'", false), ("people=false", false), ("broken=[", false)] {
        std::fs::write(&config, raw).unwrap();
        assert_eq!(configured(f.home.path()), enabled, "{raw}");
    }
    std::fs::remove_file(&config).unwrap();
    assert!(!configured(f.home.path()));
    std::fs::create_dir(&config).unwrap();
    assert!(!configured(f.home.path()));
    std::fs::remove_dir(&config).unwrap();
    #[cfg(unix)]
    {
        let target = f.home.path().join("thread-settings.toml");
        std::fs::write(&target, "[people]\nmember_threads=true\n").unwrap();
        std::os::unix::fs::symlink(&target, &config).unwrap();
        assert!(!configured(f.home.path()));
        std::fs::remove_file(&config).unwrap();
    }
    std::fs::write(&config, "[people]\n").unwrap();
    f.inbound(SID, "123").await;
    std::fs::write(&config, "[people]\nmember_threads=false").unwrap();
    assert!(read(f.home.path(), &f.sessions, &f.user, "sales").await.is_err());
    sweep(f.home.path(), &f.sessions).await.unwrap();
    assert_eq!(f.link_count().await, 0);
}

#[tokio::test]
async fn member_threads_migration_idempotent_in_sessions_db() {
    let f = Fixture::new().await;
    f.inbound(SID, "123").await;
    let before = f.read().await.unwrap();
    let before_presence = presence(f.home.path(), &f.sessions, &f.user, "sales").await.unwrap();
    let conn = f.sessions.acquire().await;
    // Preserve unrelated schema versions and legacy session/message data.
    conn.pragma_update(None, "user_version", 42).unwrap();
    let before_messages: Vec<(i64, String)> = conn.prepare(
        "SELECT id,content FROM session_messages WHERE session_id=?1 ORDER BY id",
    ).unwrap().query_map([SID], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
        .collect::<rusqlite::Result<_>>().unwrap();
    let before_tables: Vec<(String, i64, String)> = conn.prepare(
        "SELECT name,rootpage,sql FROM sqlite_master WHERE type='table' ORDER BY name",
    ).unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap()
        .collect::<rusqlite::Result<_>>().unwrap();
    drop(conn);
    for _ in 0..2 {
        let reopened = SessionManager::new(&f.home.path().join("sessions.db")).unwrap();
        let conn = store::open(&reopened).await.unwrap();
        assert_eq!(store::thread(&conn, &f.user.user_id, "sales").unwrap(), Some(before.thread.clone()));
        assert_eq!(store::presence(&conn, &f.user.user_id, "sales").unwrap(), before_presence);
        let links = store::links(&conn, &before.thread.id).unwrap();
        assert_eq!(links, before.links);
        let messages: Vec<(i64, String)> = conn.prepare(
            "SELECT id,content FROM session_messages WHERE session_id=?1 ORDER BY id",
        ).unwrap().query_map([SID], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
            .collect::<rusqlite::Result<_>>().unwrap();
        assert_eq!(messages, before_messages);
        let tables: Vec<(String, i64, String)> = conn.prepare(
            "SELECT name,rootpage,sql FROM sqlite_master WHERE type='table' ORDER BY name",
        ).unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap()
            .collect::<rusqlite::Result<_>>().unwrap();
        assert_eq!(tables, before_tables);
        assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), 42);
        assert_eq!(conn.query_row(
            "SELECT count(*) FROM session_migrations WHERE name='m188_member_threads_v1'",
            [], |r| r.get::<_, i64>(0),
        ).unwrap(), 1);
    }
}

#[tokio::test]
async fn missing_member_threads_migration_denies() {
    let f = Fixture::new().await;
    f.inbound(SID, "123").await;
    f.sessions.acquire().await.execute(
        "DELETE FROM session_migrations WHERE name='m188_member_threads_v1'", [],
    ).unwrap();
    assert!(store::open(&f.sessions).await.is_err());
    assert!(read(f.home.path(), &f.sessions, &f.user, "sales").await.is_err());
    assert!(open(f.home.path(), &f.sessions, &f.user, "sales").await.is_err());
}

#[tokio::test]
async fn member_threads_never_create_threads_db() {
    let f = Fixture::new().await;
    assert!(f.read().await.is_none());
    assert!(presence(f.home.path(), &f.sessions, &f.user, "sales").await.unwrap().is_empty());
    open(f.home.path(), &f.sessions, &f.user, "sales").await.unwrap();
    f.inbound(SID, "123").await;
    assert_eq!(f.read().await.unwrap().links.len(), 1);
    assert_eq!(presence(f.home.path(), &f.sessions, &f.user, "sales").await.unwrap().len(), 1);
    sweep(f.home.path(), &f.sessions).await.unwrap();
    std::fs::write(f.home.path().join("config.toml"), "[people]\nmember_threads=false").unwrap();
    sweep(f.home.path(), &f.sessions).await.unwrap();
    assert_eq!(f.link_count().await, 0);
    assert!(f.home.path().join("sessions.db").is_file());
    for relative in ["threads.db", "threads.db-wal", "threads.db-shm", "run/native/threads.db"] {
        assert!(!f.home.path().join(relative).exists(), "unexpected {relative}");
    }
}

#[tokio::test]
async fn member_keys_and_suspended_members_cannot_read() {
    let f = Fixture::new().await;
    f.inbound(SID, "123").await;
    let mut key = f.user.clone();
    key.member_key_id = Some("member-key".into());
    assert!(read(f.home.path(), &f.sessions, &key, "sales").await.is_err());
    assert!(open(f.home.path(), &f.sessions, &key, "sales").await.is_err());
    let conn = Connection::open(f.home.path().join("users.db")).unwrap();
    conn.execute("UPDATE users SET status='suspended' WHERE id=?1", [&f.user.user_id]).unwrap();
    assert!(read(f.home.path(), &f.sessions, &f.user, "sales").await.is_err());
    sweep(f.home.path(), &f.sessions).await.unwrap();
    assert_eq!(f.link_count().await, 0);
}

#[tokio::test]
async fn googlechat_requires_verified_dm_and_current_sender() {
    let f = Fixture::new().await;
    let sid = "googlechat:spaces/DM123#agent:sales";
    f.users.bind_channel_identity(&f.user.user_id, "googlechat", "users/123", true).unwrap();
    f.inbound(sid, "users/123").await;
    assert_eq!(f.link_count().await, 0);
    f.users.record_googlechat_dm("bot", "spaces/DM123", "users/123").unwrap();
    f.inbound(sid, "users/123").await;
    assert_eq!(f.link_count().await, 1);
    assert_eq!(f.read().await.unwrap().links[0].channel, "googlechat");
    f.users.unbind_channel_identity("googlechat", "users/123").unwrap();
    sweep(f.home.path(), &f.sessions).await.unwrap();
    assert_eq!(f.link_count().await, 0);
}

#[tokio::test]
async fn presence_preserves_microseconds_and_ignores_older_events() {
    let f = Fixture::new().await;
    let conn = store::open(&f.sessions).await.unwrap();
    let first = "2026-12-01T00:00:00.000001+00:00";
    let second = "2026-12-01T00:00:00.000002+00:00";
    store::inbound(&conn, "member", "sales", SID, "telegram", first).unwrap();
    store::inbound(&conn, "member", "sales", SID, "telegram", second).unwrap();
    store::inbound(&conn, "member", "sales", SID, "telegram", first).unwrap();
    assert_eq!(store::presence(&conn, "member", "sales").unwrap()[0].last_inbound_at, second);
}
