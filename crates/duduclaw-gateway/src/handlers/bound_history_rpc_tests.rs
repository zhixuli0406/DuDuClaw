use super::*;

const ID: &str = "telegram:123";
const SINCE: &str = "2026-12-02T01:00:00.123456+00:00";
const TEXT: &str = "我的電話0912-345-678、信箱me@example.com";

struct Fixture {
    home: tempfile::TempDir,
    handler: MethodHandler,
    db: Arc<UserDb>,
    sessions: Arc<crate::session::SessionManager>,
    reader: UserContext,
}

async fn fixture() -> Fixture {
    let home = crate::fs_safe::private_test_home().unwrap();
    std::fs::write(home.path().join("config.toml"), "[people]\n[member_api_keys]\nenabled=true\n").unwrap();
    let db = Arc::new(UserDb::new(&home.path().join("users.db")).unwrap());
    let user = db.create_user("own-channel@test.invalid", "Member", "Test-Password-12345", UserRole::Employee).unwrap();
    db.bind_agent(&user.id, "sales", AccessLevel::Operator).unwrap();
    db.bind_channel_identity(&user.id, "telegram", "123", true).unwrap();
    let since = chrono::DateTime::parse_from_rfc3339(SINCE).unwrap().timestamp_micros();
    rusqlite::Connection::open(home.path().join("users.db")).unwrap().execute(
        "UPDATE channel_identities SET verified_at=?1 WHERE user_id=?2", params![since, user.id]).unwrap();
    let reader = db.live_user_context(&user.id).unwrap().unwrap();
    let handler = MethodHandler::new(home.path().into()).await;
    handler.set_test_edition(Some(duduclaw_core::EditionProfile::Enterprise)).await;
    handler.set_user_db(db.clone(), Arc::new(JwtConfig::new(b"own-channel-test-secret-32-bytes!!"))).await;
    let sessions = Arc::new(crate::session::SessionManager::new(&home.path().join("sessions.db")).unwrap());
    let registry = Arc::new(RwLock::new(duduclaw_agent::AgentRegistry::new(home.path().join("agents"))));
    let (tx, _) = tokio::sync::broadcast::channel(16);
    handler.set_reply_ctx(Arc::new(crate::channel_reply::ReplyContext::new(
        registry, home.path().into(), sessions.clone(), Arc::new(RwLock::new(HashMap::new())), tx,
    ))).await;
    {
        let c = sessions.acquire().await;
        for id in [ID, "telegram:456", "telegram:-100123", "discord:123"] {
            c.execute("INSERT INTO sessions(id,agent_id,last_active,created_at,origin_kind,title) VALUES (?1,'sales',?2,?2,'channel','PRE-BINDING TITLE')", params![id,SINCE]).unwrap();
            c.execute("INSERT INTO session_messages(session_id,role,content,timestamp) VALUES (?1,'user','PRE-BINDING SECRET','2026-12-02T01:00:00.123455Z')", [id]).unwrap();
            c.execute("INSERT INTO session_messages(session_id,role,content,timestamp) VALUES (?1,'user',?2,?3)", params![id,TEXT,SINCE]).unwrap();
        }
    }
    Fixture { home, handler, db, sessions, reader }
}

fn payload(frame: WsFrame) -> Value {
    match frame {
        WsFrame::Response { ok: true, payload: Some(value), .. } => value,
        other => panic!("expected success: {other:?}"),
    }
}
fn denied(frame: WsFrame) -> Value {
    match frame {
        WsFrame::Response { ok: false, error: Some(error), .. } => error,
        other => panic!("expected denial: {other:?}"),
    }
}
async fn history(f: &Fixture, id: &str) -> Value {
    payload(f.handler.handle_chat_sessions_history(json!({"session_id":id}), &f.reader).await)
}

#[tokio::test]
async fn operator_reads_only_since_binding_with_badge_handle_and_per_read_audit() {
    let f = fixture().await;
    let list = payload(f.handler.handle_chat_sessions_list(json!({"agent_id":"sales"}), &f.reader).await);
    let own = list["sessions"].as_array().unwrap().iter().find(|row| row["own_channel"] == true).unwrap();
    assert_eq!(own["channel"], "telegram");
    assert_eq!(own["history_from"], SINCE);
    assert_eq!(own["read_only"], true);
    assert_eq!(own["continue_available"], true);
    assert_eq!(own["turns"], 1);
    assert_eq!(own["title"], "telegram conversation");
    let handle = own["session_id"].as_str().unwrap();
    assert!(handles::is_handle(handle));
    assert!(!list.to_string().contains("PRE-BINDING"));
    assert!(!list.to_string().contains(ID));
    for id in [ID, handle] {
        let result = history(&f, id).await;
        assert_eq!(result["privacy_mode"], "own_channel");
        assert_eq!(result["history_from"], SINCE);
        assert_eq!(result["read_only"], true);
        assert_eq!(result["continue_available"], true);
        assert_eq!(result["messages"].as_array().unwrap().len(), 1);
        assert_eq!(result["messages"][0]["content"], TEXT);
    }
    let audit = std::fs::read_to_string(f.home.path().join("security_audit.jsonl")).unwrap();
    let events: Vec<Value> = audit.lines().map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|row| row["event_type"] == "own_channel_history_viewed").collect();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["details"]["viewer"], f.reader.user_id);
    assert_eq!(events[0]["details"]["agent"], "sales");
    assert_eq!(events[0]["details"]["channel"], "telegram");
    assert_eq!(events[0]["details"]["session"], audit::session_digest(f.home.path(), ID).unwrap());
    assert!(!audit.contains(TEXT));
    assert!(!audit.contains(ID));
}

#[tokio::test]
async fn foreign_groups_and_discord_stay_masked_and_manager_classification_stays_external() {
    let f = fixture().await;
    for id in ["telegram:456", "telegram:-100123", "discord:123"] {
        let result = history(&f, id).await;
        assert_eq!(result["privacy_mode"], "masked");
        assert!(!result.to_string().contains("0912-345-678"));
        assert!(!result.to_string().contains("me@example.com"));
    }
    let origin = crate::session_origin::SessionOrigin::of_kind(crate::session_origin::OriginKind::Channel);
    assert!(matches!(crate::team_history::classify::classify(ID, Some(&origin), &f.reader.user_id,
        &std::collections::BTreeSet::new()), crate::team_history::classify::HistoryClass::External { .. }));
}

#[tokio::test]
async fn reassignment_revokes_old_handle_and_inflight_binding_proof() {
    let mut f = fixture().await;
    let handle = history(&f, ID).await["session_id"].as_str().unwrap().to_owned();
    let proof = OwnChannels::load(f.home.path(), &f.reader).unwrap();
    let other = f.db.create_user("other@test.invalid", "Other", "Test-Password-12345", UserRole::Employee).unwrap();
    f.db.unbind_channel_identity("telegram", "123").unwrap();
    f.db.bind_channel_identity(&other.id, "telegram", "123", true).unwrap();
    assert_eq!(proof.recheck(f.home.path(), &f.reader).unwrap_err(), "history authority changed; refresh");
    assert_eq!(denied(f.handler.handle_chat_sessions_history(json!({"session_id":handle}), &f.reader).await),
        "session not found");
    // A new login can resolve the routing handle but cannot recover own-channel access.
    f.reader = f.db.live_user_context(&f.reader.user_id).unwrap().unwrap();
    let result = history(&f, &handle).await;
    assert_eq!(result["privacy_mode"], "masked");
    assert!(!result.to_string().contains("0912-345-678"));
    assert_eq!(f.handler.bound_own_channel_history(&f.reader, ID, "sales", "telegram", SINCE, 100).await.unwrap_err(),
        "history authority changed; refresh");
    let list = payload(f.handler.handle_chat_sessions_list(json!({"agent_id":"sales"}), &f.reader).await);
    assert!(list["sessions"].as_array().unwrap().iter().all(|row| row["own_channel"] == false));
}

#[tokio::test]
async fn member_key_cannot_list_read_or_restore_own_channel_even_with_owner_binding() {
    let f = fixture().await;
    f.db.bind_agent(&f.reader.user_id, "sales", AccessLevel::Owner).unwrap();
    let issued = f.db.member_key_create(&f.reader.user_id, "history", 1, f.reader.credential_epoch, true, &[]).unwrap();
    let key = crate::member_keys::authenticate(f.home.path(), &f.db, &issued.secret).unwrap();
    let handle = handles::issue(f.home.path(), &key.user_id, ID).unwrap();
    let list = payload(f.handler.handle("chat.sessions.list", json!({"agent_id":"sales"}), &key).await);
    assert!(list["sessions"].as_array().unwrap().is_empty());
    for id in [ID, handle.as_str()] {
        assert_eq!(denied(f.handler.handle("chat.sessions.history", json!({"session_id":id}), &key).await), "session not found");
    }
    assert_eq!(f.handler.bound_own_channel_history(&key, ID, "sales", "telegram", SINCE, 100).await.unwrap_err(), "session not found");
    f.sessions.acquire().await.execute("UPDATE sessions SET archived_at=?1,archive_reason='retention'", [SINCE]).unwrap();
    assert_eq!(denied(f.handler.handle("chat.sessions.restore", json!({"session_id":handle}), &key).await), "session not found");
}

#[tokio::test]
async fn own_channel_restore_and_attachment_handles_are_refused() {
    let f = fixture().await;
    let reference = crate::chat_attachments::Reference {
        session: ID.into(), message: 1, agent: "sales".into(), path: "secret.pdf".into(), name: "secret.pdf".into(),
    };
    let handle = handles::issue_attachment(f.home.path(), &f.reader.user_id, &serde_json::to_string(&reference).unwrap()).unwrap();
    assert_eq!(f.handler.history_attachment_bytes(&f.reader, &handle, 1024).await.err().unwrap(), "attachment unavailable");
    f.sessions.acquire().await.execute("UPDATE sessions SET archived_at=?1,archive_reason='retention' WHERE id=?2", params![SINCE,ID]).unwrap();
    let handle = handles::issue(f.home.path(), &f.reader.user_id, ID).unwrap();
    assert_eq!(denied(f.handler.handle_chat_sessions_restore(json!({"session_id":handle}), &f.reader).await), "session not found");
    assert!(f.sessions.archive_state(ID).await.unwrap().is_some());
}

#[tokio::test]
async fn audit_failure_refuses_own_channel_transcript() {
    let f = fixture().await;
    let audit = f.home.path().join("security_audit.jsonl");
    if audit.exists() { std::fs::remove_file(&audit).unwrap(); }
    std::fs::create_dir(f.home.path().join("security_audit.jsonl")).unwrap();
    assert_eq!(denied(f.handler.handle_chat_sessions_history(json!({"session_id":ID}), &f.reader).await), "audit_unavailable");
}

#[tokio::test]
async fn disabled_or_unreadable_setting_reverts_to_masked_and_fences_proof() {
    let f = fixture().await;
    let proof = OwnChannels::load(f.home.path(), &f.reader).unwrap();
    for config in ["[people]\nown_channel_history=false", "[people]\nown_channel_history='true'", "broken=["] {
        std::fs::write(f.home.path().join("config.toml"), config).unwrap();
        assert!(proof.recheck(f.home.path(), &f.reader).is_err());
        let list = payload(f.handler.handle_chat_sessions_list(json!({"agent_id":"sales"}), &f.reader).await);
        assert!(list["sessions"].as_array().unwrap().iter().all(|row| row["own_channel"] == false));
    }
    std::fs::remove_file(f.home.path().join("config.toml")).unwrap();
    assert!(proof.recheck(f.home.path(), &f.reader).is_err());
    let list = payload(f.handler.handle_chat_sessions_list(json!({"agent_id":"sales"}), &f.reader).await);
    assert!(list["sessions"].as_array().unwrap().iter().all(|row| row["own_channel"] == false));
    std::fs::write(f.home.path().join("config.toml"), "[people]\nown_channel_history=false").unwrap();
    assert_eq!(history(&f, ID).await["privacy_mode"], "masked");
}

#[tokio::test]
async fn own_channel_list_hides_post_binding_title_and_notices_keep_display_semantics() {
    let f = fixture().await;
    {
        let c = f.sessions.acquire().await;
        c.execute("DELETE FROM session_messages WHERE session_id=?1 AND content='PRE-BINDING SECRET'", [ID]).unwrap();
        c.execute("UPDATE sessions SET title='New title' WHERE id=?1", [ID]).unwrap();
        let notice = crate::session_notice::format_notice(crate::session_notice::NoticeKind::Reminder,
            "test", "Reminder", "sales", SINCE, "提醒原文");
        c.execute("INSERT INTO session_messages(session_id,role,content,timestamp,notice_kind) VALUES (?1,'assistant',?2,?3,'reminder')",
            params![ID,notice,SINCE]).unwrap();
        c.execute("INSERT INTO session_messages(session_id,role,content,timestamp,notice_kind,hidden) VALUES (?1,'assistant','failure',?2,'turn_failure',1)", params![ID,SINCE]).unwrap();
    }
    let list = payload(f.handler.handle_chat_sessions_list(json!({"agent_id":"sales"}), &f.reader).await);
    let row = list["sessions"].as_array().unwrap().iter().find(|row| row["own_channel"] == true).unwrap();
    assert_eq!(row["title"], "telegram conversation");
    assert_eq!(row["title_masked"], true);
    assert!(!list.to_string().contains("New title"));
    assert_eq!(row["turns"], 3);
    let result = history(&f, ID).await;
    assert_eq!(result["messages"][1]["notice_kind"], "reminder");
    assert!(result["messages"][1]["content"].as_str().unwrap().contains("提醒原文"));
    assert!(!result.to_string().contains("<channel_notice"));
    assert_eq!(result["messages"][2]["notice_kind"], "turn_failure");
    // Even invisible pre-binding material could have contributed to a title.
    f.sessions.acquire().await.execute(
        "INSERT INTO session_messages(session_id,role,content,timestamp,hidden) VALUES (?1,'tool','old tool result','2026-12-01T00:00:00Z',1)", [ID]).unwrap();
    let list = payload(f.handler.handle_chat_sessions_list(json!({"agent_id":"sales"}), &f.reader).await);
    let row = list["sessions"].as_array().unwrap().iter().find(|row| row["own_channel"] == true).unwrap();
    assert_eq!(row["title"], "telegram conversation");
    assert_eq!(row["turns"], 3);
}

#[tokio::test]
async fn empty_and_malformed_timestamps_are_excluded_from_own_channel_history() {
    let f = fixture().await;
    {
        let c = f.sessions.acquire().await;
        c.execute("INSERT INTO session_messages(session_id,role,content,timestamp) VALUES (?1,'user','EMPTY TIMESTAMP SECRET','')", [ID]).unwrap();
        c.execute("INSERT INTO session_messages(session_id,role,content,timestamp) VALUES (?1,'user','MALFORMED TIMESTAMP SECRET','not-a-timestamp')", [ID]).unwrap();
    }

    let list = payload(f.handler.handle("chat.sessions.list", json!({"agent_id":"sales"}), &f.reader).await);
    let row = list["sessions"].as_array().unwrap().iter().find(|row| row["own_channel"] == true).unwrap();
    assert_eq!(row["turns"], 1);
    assert!(!list.to_string().contains("TIMESTAMP SECRET"));

    let result = history(&f, ID).await;
    assert_eq!(result["messages"].as_array().unwrap().len(), 1);
    assert_eq!(result["messages"][0]["content"], TEXT);
    assert!(!result.to_string().contains("TIMESTAMP SECRET"));
}

#[tokio::test]
async fn other_users_session_never_returns_cards() {
    let f = fixture().await;
    let id = "webchat:other-user-cards";
    f.sessions.get_or_create(id, "sales").await.unwrap();
    {
        let conn = f.sessions.acquire().await;
        conn.execute("UPDATE sessions SET origin_kind='webchat_user', owner_user_id='another-user', origin_at=?2 WHERE id=?1", params![id, SINCE]).unwrap();
    }
    let card = crate::session::StoredCardRef { kind: crate::webchat::CardKind::Task, id: "secret-task".into() };
    f.sessions.append_message_with_card_ref(id, "secret", 1, Some(&card)).await.unwrap();
    let error = denied(f.handler.handle_chat_sessions_history(json!({"session_id":id}), &f.reader).await);
    assert!(!error.to_string().contains("secret-task"));
}
