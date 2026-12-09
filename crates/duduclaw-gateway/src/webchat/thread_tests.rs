// Included in webchat::tests so the package's thread filter discovers these tests.
struct ThreadFixture {
    home: tempfile::TempDir,
    users: UserDb,
    sessions: crate::session::SessionManager,
    user: duduclaw_auth::UserContext,
    other: duduclaw_auth::UserContext,
}

impl ThreadFixture {
    async fn new() -> Self {
        let home = crate::fs_safe::private_test_home().unwrap();
        std::fs::write(home.path().join("config.toml"), "[people]\n").unwrap();
        let users = UserDb::new(&home.path().join("users.db")).unwrap();
        let user = users.create_user("thread-live@test.invalid", "Member", "Test-Password-12345", UserRole::Employee).unwrap();
        let other = users.create_user("thread-other@test.invalid", "Admin", "Test-Password-12345", UserRole::Admin).unwrap();
        users.bind_channel_identity(&user.id, "telegram", "123", true).unwrap();
        let user = users.live_user_context(&user.id).unwrap().unwrap();
        let other = users.live_user_context(&other.id).unwrap().unwrap();
        let sessions = crate::session::SessionManager::new(&home.path().join("sessions.db")).unwrap();
        Self { home, users, sessions, user, other }
    }

    async fn anchor(&self) -> crate::member_thread::MemberThread {
        crate::member_thread::open(self.home.path(), &self.sessions, &self.user, "sales").await.unwrap()
    }

    async fn authorize(&self, user: &str, agent: &str, session: &str, key: bool) -> Result<bool, String> {
        crate::member_thread::live::authorize_anchor(self.home.path(), &self.sessions, user, agent, session, key).await
    }
}

#[tokio::test]
async fn anchor_send_requires_thread_owner() {
    let f = ThreadFixture::new().await;
    let thread = f.anchor().await;
    assert!(f.authorize(&f.user.user_id, "sales", &thread.anchor_session, false).await.unwrap());
    assert!(f.authorize(&f.other.user_id, "sales", &thread.anchor_session, false).await.is_err());
    assert!(f.authorize(&f.user.user_id, "other-agent", &thread.anchor_session, false).await.is_err());
    assert!(f.authorize(&f.user.user_id, "sales", &thread.anchor_session, true).await.is_err());
    let forged = compose_session_id(&format!("webchat:webchat:{}:thread-fake", webchat_owner_tag(&f.user.user_id)), Some("sales"), None);
    assert!(owns_webchat_session(&forged, &webchat_owner_tag(&f.user.user_id)));
    assert!(f.authorize(&f.user.user_id, "sales", &forged, false).await.is_err());
    // A channel session cannot be used as the anchor, even if linked to this member.
    assert!(!f.authorize(&f.user.user_id, "sales", "telegram:123#agent:sales", false).await.unwrap());
    std::fs::write(f.home.path().join("config.toml"), "[people]\nmember_threads=false\n").unwrap();
    assert_eq!(f.authorize(&f.user.user_id, "sales", &thread.anchor_session, false).await.unwrap_err(), "member threads disabled");
}

#[tokio::test]
async fn reply_stays_in_webchat() {
    let f = ThreadFixture::new().await;
    let thread = f.anchor().await;
    // The exact P1/P2 anchor is resumed; it is never recomposed as a channel
    // destination or routed to a mentioned employee's connection bucket.
    assert!(is_thread_anchor(&thread.anchor_session));
    let route = thread_route(&thread.anchor_session, Some("sales")).unwrap();
    assert_eq!(route.agent.as_deref(), Some("sales"));
    assert!(!route.switched && !route.called);
    assert_eq!(thread.anchor_session, compose_session_id(
        &format!("webchat:webchat:{}:thread-{}", webchat_owner_tag(&f.user.user_id), thread.id), Some("sales"), None));
    f.sessions.append_message_with_id(&thread.anchor_session, "user", "@other-agent hello", 1).await.unwrap();
    f.sessions.append_message_with_id(&thread.anchor_session, "assistant", "workbench reply", 1).await.unwrap();
    assert_eq!(f.sessions.get_messages(&thread.anchor_session).await.unwrap().len(), 2);
    assert!(f.sessions.get_messages("telegram:123#agent:sales").await.unwrap().is_empty());
    assert!(thread_route("webchat:webchat:tag:ordinary#conv:thread-x", Some("sales")).is_none());
}

#[tokio::test]
async fn channel_turn_emits_thread_updated_to_owner_only() {
    use crate::member_thread::live;
    let f = ThreadFixture::new().await;
    let (_a, mut first) = live::subscribe(f.home.path(), &f.user.user_id);
    let (_b, mut second) = live::subscribe(f.home.path(), &f.user.user_id);
    let (_c, mut other) = live::subscribe(f.home.path(), &f.other.user_id);
    let elsewhere = crate::fs_safe::private_test_home().unwrap();
    let (_d, mut other_home) = live::subscribe(elsewhere.path(), &f.user.user_id);
    let sid = "telegram:123#agent:sales";
    let session = f.sessions.get_or_create_with_origin(sid, "sales", &crate::session_origin::SessionOrigin::of_kind(
        crate::session_origin::OriginKind::Channel)).await.unwrap();
    let id = f.sessions.append_message_with_id(sid, "user", "channel inbound", 1).await.unwrap();
    crate::member_thread::record_turn(f.home.path(), &f.sessions, sid, "sales", "123", id, Some(&session.created_at)).await;
    live::changed(f.home.path(), &f.sessions, sid).await;
    let update = first.try_recv().unwrap();
    assert_eq!(update.thread_id, second.try_recv().unwrap().thread_id);
    assert!(live::visible(f.home.path(), &f.sessions, &f.user, &update).await);
    assert!(!live::visible(f.home.path(), &f.sessions, &f.other, &update).await);
    assert!(other.try_recv().is_err());
    assert!(other_home.try_recv().is_err());
    f.sessions.append_message_with_id(sid, "assistant", "channel reply", 1).await.unwrap();
    live::changed(f.home.path(), &f.sessions, sid).await;
    assert_eq!(first.try_recv().unwrap().thread_id, update.thread_id);
    let conn = rusqlite::Connection::open(f.home.path().join("users.db")).unwrap();
    conn.execute("DELETE FROM channel_identities WHERE user_id=?1", [&f.user.user_id]).unwrap();
    assert!(!live::visible(f.home.path(), &f.sessions, &f.user, &update).await);
    live::changed(f.home.path(), &f.sessions, sid).await;
    assert!(first.try_recv().is_err());
    assert!(other.try_recv().is_err());
    // Keep the authoritative DB alive for the entire turn fixture.
    assert!(f.users.live_user_context(&f.user.user_id).unwrap().is_some());
}
