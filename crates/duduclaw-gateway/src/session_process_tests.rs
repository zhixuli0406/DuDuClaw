// Included in session::tests so the package's narrow test filter covers it.
#[test]
fn process_json_migration_idempotent_and_v186_columns_readable() {
    let conn = Connection::open_in_memory().unwrap();
    // Pre-v1.87 session/message shape, with the v1.86 named-column contract.
    conn.execute_batch("CREATE TABLE sessions (
        id TEXT PRIMARY KEY, agent_id TEXT NOT NULL, summary TEXT DEFAULT '',
        total_tokens INTEGER DEFAULT 0, last_active TEXT NOT NULL,
        model TEXT DEFAULT 'auto', created_at TEXT NOT NULL);
        CREATE TABLE session_messages (
        id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL REFERENCES sessions(id),
        role TEXT NOT NULL, content TEXT NOT NULL, tokens INTEGER DEFAULT 0,
        timestamp TEXT NOT NULL, hidden INTEGER NOT NULL DEFAULT 0, notice_kind TEXT NULL,
        undone_at TEXT, delivery_pending INTEGER NOT NULL DEFAULT 0, client_msg_id TEXT);
        INSERT INTO sessions VALUES ('webchat:old','worker','old summary',7,'2026-12-01','auto','2026-12-01');
        INSERT INTO session_messages VALUES (1,'webchat:old','assistant','old reply',7,'2026-12-01',0,NULL,NULL,0,'legacy-client');").unwrap();
    for _ in 0..3 { SessionManager::init_tables(&conn).unwrap(); }
    let columns: Vec<(String, String, bool)> = conn.prepare("PRAGMA table_info(session_messages)")
        .unwrap().query_map([], |r| Ok((r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap().collect::<rusqlite::Result<_>>().unwrap();
    assert_eq!(columns.iter().filter(|(n, _, _)| n == "process_json").count(), 1);
    assert_eq!(columns.last().unwrap(), &("process_json".into(), "TEXT".into(), false));
    let old: (String, String, i64, String, bool) = conn.query_row(
        "SELECT role,content,tokens,timestamp,process_json IS NULL FROM session_messages WHERE id=1",
        [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))).unwrap();
    assert_eq!(old, ("assistant".into(), "old reply".into(), 7, "2026-12-01".into(), true));
    assert_eq!(conn.query_row("SELECT client_msg_id FROM session_messages WHERE id=1", [], |r| r.get::<_, String>(0)).unwrap(), "legacy-client");
    conn.execute("UPDATE session_messages SET process_json='{}' WHERE id=1", []).unwrap();
    SessionManager::init_tables(&conn).unwrap();
    assert_eq!(conn.query_row("SELECT process_json FROM session_messages WHERE id=1", [], |r| r.get::<_, String>(0)).unwrap(), "{}");
    // Old binaries' explicit columns remain writable after upgrade.
    conn.execute("INSERT INTO session_messages(session_id,role,content,tokens,timestamp)
        VALUES ('webchat:old','user','old writer',1,'2026-12-02')", []).unwrap();
    assert_eq!(conn.query_row("SELECT summary FROM sessions", [], |r| r.get::<_, String>(0)).unwrap(), "old summary");
}

#[test]
fn process_json_persist_defaults_and_fail_closed_config() {
    use crate::thinking::policy::ThinkingConfig;
    let home = tempfile::tempdir().unwrap();
    assert!(ThinkingConfig::default().persist);
    assert!(!ThinkingConfig::from_home(home.path()).persist);
    let path = home.path().join("config.toml");
    for (text, expected) in [("", true), ("[thinking]", true),
        ("[thinking]\npersist=true", true), ("[thinking]\npersist=false", false),
        ("[thinking]\npersist='yes'", false), ("[thinking]\npersist=1", false),
        ("thinking=true", false), ("invalid = [", false)] {
        std::fs::write(&path, text).unwrap();
        assert_eq!(ThinkingConfig::from_home(home.path()).persist, expected, "{text}");
    }
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(!ThinkingConfig::from_home(home.path()).persist);
}

#[tokio::test]
async fn process_json_write_requires_live_assistant_in_same_webchat() {
    let tmp = NamedTempFile::new().unwrap();
    let mgr = SessionManager::new(tmp.path()).unwrap();
    for sid in ["webchat:one", "webchat:two", "telegram:one"] {
        mgr.get_or_create(sid, "worker").await.unwrap();
        mgr.append_message(sid, "assistant", "reply", 1).await.unwrap();
    }
    let id = mgr.webchat_history("webchat:one").await.unwrap()[0].id;
    assert!(!mgr.set_message_process("webchat:two", id, "{}").await.unwrap());
    let channel_id = mgr.webchat_history("telegram:one").await.unwrap()[0].id;
    assert!(!mgr.set_message_process("telegram:one", channel_id, "{}").await.unwrap());
    mgr.append_message("webchat:one", "user", "request", 1).await.unwrap();
    let user_id = mgr.webchat_history("webchat:one").await.unwrap()[1].id;
    assert!(!mgr.set_message_process("webchat:one", user_id, "{}").await.unwrap());
    for predicate in ["hidden=1", "undone_at='refused'", "delivery_pending=1"] {
        mgr.acquire().await.execute(&format!("UPDATE session_messages SET {predicate} WHERE id=?1"), [id]).unwrap();
        assert!(!mgr.set_message_process("webchat:one", id, "{}").await.unwrap());
        mgr.acquire().await.execute("UPDATE session_messages SET hidden=0,undone_at=NULL,delivery_pending=0 WHERE id=?1", [id]).unwrap();
    }
    assert!(mgr.set_message_process("webchat:one", id, "{\"version\":1}").await.unwrap());
    assert_eq!(mgr.webchat_history("webchat:one").await.unwrap()[0].process_json.as_deref(), Some("{\"version\":1}"));
    mgr.acquire().await.execute("UPDATE session_messages SET process_json=NULL WHERE id=?1", [id]).unwrap();
    mgr.delete_session("webchat:one").await.unwrap();
    assert!(!mgr.set_message_process("webchat:one", id, "{}").await.unwrap());
    assert_eq!(mgr.acquire().await.query_row("SELECT COUNT(*) FROM session_messages WHERE process_json IS NOT NULL", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
}

#[tokio::test]
async fn process_json_excluded_from_model_context_and_handoff() {
    let tmp = NamedTempFile::new().unwrap();
    let mgr = SessionManager::new(tmp.path()).unwrap();
    for sid in ["webchat:source", "telegram:target"] { mgr.get_or_create(sid, "worker").await.unwrap(); }
    mgr.append_message("webchat:source", "assistant", "public answer", 1).await.unwrap();
    let id = mgr.webchat_history("webchat:source").await.unwrap()[0].id;
    assert!(mgr.set_message_process("webchat:source", id, "private-process-marker").await.unwrap());
    let messages = mgr.get_messages("webchat:source").await.unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].content, "public answer");
    mgr.handoff_session("webchat:source", "telegram:target").await.unwrap();
    assert_eq!(mgr.acquire().await.query_row("SELECT COUNT(*) FROM session_messages WHERE session_id='telegram:target' AND process_json IS NOT NULL", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
}


#[tokio::test]
async fn process_json_rechecks_redaction_after_waiting_for_database_lock() {
    let home = crate::fs_safe::private_test_home().unwrap();
    std::fs::write(home.path().join("config.toml"), "[redaction]\nenabled=false").unwrap();
    let mgr = SessionManager::new(&home.path().join("sessions.db")).unwrap();
    let sid = "webchat:poison-lock";
    mgr.get_or_create(sid, "worker").await.unwrap();
    mgr.append_message(sid, "assistant", "answer", 1).await.unwrap();
    let id = mgr.webchat_history(sid).await.unwrap()[0].id;
    // acquire() can use any connection; exhaust the pool to force the wait.
    let mut locks = Vec::new();
    for _ in 0..mgr.pool.len() { locks.push(mgr.acquire().await); }
    let called = std::cell::Cell::new(false);
    let write = mgr.set_message_process_checked(sid, id, "{}", || {
        called.set(true);
        crate::thinking::redaction_for_display(home.path()).permits_process()
    });
    tokio::pin!(write);
    tokio::select! {
        biased;
        _ = &mut write => panic!("write must wait for database lock"),
        _ = tokio::task::yield_now() => {}
    }
    assert!(!called.get());
    std::fs::write(home.path().join("config.toml"), "[redaction]\nenabled=true").unwrap();
    crate::redaction_sources::set_current(home.path(), crate::redaction_sources::RedactionState::Poisoned);
    drop(locks);
    assert!(!write.await.unwrap());
    assert!(called.get());
    assert!(mgr.webchat_history(sid).await.unwrap()[0].process_json.is_none());
}
