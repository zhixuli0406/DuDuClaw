use super::*;
fn db() -> Connection {
    let c = Connection::open_in_memory().unwrap();
    c.execute_batch("CREATE TABLE sessions(id TEXT PRIMARY KEY,agent_id TEXT,origin_kind TEXT,owner_user_id TEXT,title TEXT,last_active TEXT,archived_at TEXT,archive_reason TEXT,user_cleared_at TEXT);CREATE TABLE session_messages(id INTEGER PRIMARY KEY,session_id TEXT,role TEXT,content TEXT,tokens INTEGER,timestamp TEXT,hidden INTEGER DEFAULT 0,undone_at TEXT,notice_kind TEXT);").unwrap();
    c
}
fn session(c: &Connection, id: &str, kind: &str, owner: &str, time: &str) {
    c.execute("INSERT INTO sessions(id,agent_id,origin_kind,owner_user_id,title,last_active) VALUES (?1,'sales',?2,?3,'TITLE SECRET',?4)",params![id,kind,owner,time]).unwrap();
}
#[test]
fn bound_history_sql_scopes_before_limit_and_never_reads_external_stored_titles() {
    let c = db();
    for i in 0..100 {
        session(
            &c,
            &format!("webchat:other:{i}"),
            "webchat_user",
            "other",
            "2026-10-24T10:00:00Z",
        );
    }
    session(
        &c,
        "webchat:mine",
        "webchat_user",
        "me",
        "2026-10-23T10:00:00Z",
    );
    let page = list(&c, "me", "sales", 1).unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].id, "webchat:mine");
    assert_eq!(page[0].title.as_deref(), Some("TITLE SECRET"));
    session(
        &c,
        "whatsapp:+886912345678",
        "channel",
        "",
        "2026-10-24T11:00:00Z",
    );
    let page = list(&c, "me", "sales", 1).unwrap();
    assert_eq!(page.len(), 1);
    assert!(matches!(page[0].class, Class::External { .. }));
    assert!(page[0].title.is_none());
    assert_eq!(
        metadata(&c, "me", "webchat:other:0")
            .unwrap()
            .unwrap()
            .class,
        Class::Hidden
    );
}
#[test]
fn bound_history_sql_hides_internal_unknown_archived_and_inconsistent_external_rows() {
    let c = db();
    for (id, kind) in [
        ("cron:task", "internal"),
        ("legacy:any", "unknown"),
        ("invalid:external", "channel"),
    ] {
        session(&c, id, kind, "", "2026-10-24T12:00:00Z");
    }
    session(
        &c,
        "webchat:archived",
        "webchat_user",
        "me",
        "2026-10-24T12:00:00Z",
    );
    c.execute(
        "UPDATE sessions SET archived_at='2026-10-24' WHERE id='webchat:archived'",
        [],
    )
    .unwrap();
    assert!(list(&c, "me", "sales", 50).unwrap().is_empty());
    assert!(metadata(&c, "me", "webchat:archived").unwrap().is_none());
}
#[test]
fn rm173_archived_reader_shows_own_clears_but_never_someone_elses() {
    let c = db();
    session(&c, "webchat:mine#cleared:1", "webchat_user", "me", "2026-10-24T12:00:00Z");
    session(&c, "line:Ucustomer#cleared:2", "channel", "", "2026-10-24T12:00:01Z");
    session(&c, "line:Uidle", "channel", "", "2026-10-24T12:00:02Z");
    c.execute(
        "UPDATE sessions SET archived_at='2026-10-25', archive_reason=CASE WHEN id LIKE '%#cleared:%' THEN 'user' ELSE 'retention' END",
        [],
    )
    .unwrap();
    let ids: Vec<_> = list_in(&c, "me", "sales", 50, true)
        .unwrap()
        .into_iter()
        .map(|m| m.id)
        .collect();
    assert_eq!(ids, ["line:Uidle", "webchat:mine#cleared:1"]);
    assert!(metadata_in(&c, "me", "line:Ucustomer#cleared:2", true).unwrap().is_none());
    assert!(metadata_in(&c, "me", "webchat:mine#cleared:1", true).unwrap().is_some());
    // Another account never sees my cleared conversation.
    assert!(list_in(&c, "you", "sales", 50, true).unwrap().iter().all(|m| m.id == "line:Uidle"));
}
#[test]
fn rm173_restored_clears_stay_out_of_the_restricted_reader_except_for_their_owner() {
    let c = db();
    session(&c, "webchat:mine#cleared:1", "webchat_user", "me", "2026-10-24T12:00:00Z");
    session(&c, "line:Ucustomer#cleared:2", "channel", "", "2026-10-24T12:00:01Z");
    session(&c, "line:Ulive", "channel", "", "2026-10-24T12:00:02Z");
    // Both clears were restored (live again) — the sticky mark stays.
    c.execute(
        "UPDATE sessions SET user_cleared_at='2026-10-25' WHERE id LIKE '%#cleared:%'",
        [],
    )
    .unwrap();
    let ids: Vec<_> = list(&c, "me", "sales", 50).unwrap().into_iter().map(|m| m.id).collect();
    assert_eq!(ids, ["line:Ulive", "webchat:mine#cleared:1"]);
    assert!(metadata(&c, "me", "line:Ucustomer#cleared:2").unwrap().is_none());
    assert!(metadata(&c, "me", "webchat:mine#cleared:1").unwrap().is_some());
}
#[test]
fn bound_history_rows_are_bounded_visible_text_and_keep_message_ids_for_masked_runs() {
    let c = db();
    session(&c, "line:x", "channel", "", "2026-10-24T12:00:00Z");
    for (i, role, hidden, undone) in [
        (1, "user", 0, None),
        (2, "assistant", 0, None),
        (3, "tool", 0, None),
        (4, "user", 1, None),
        (5, "user", 0, Some("2026-10-24")),
    ] {
        c.execute("INSERT INTO session_messages(id,session_id,role,content,tokens,timestamp,hidden,undone_at) VALUES (?1,'line:x',?2,'text',0,'2026-10-24T12:00:00Z',?3,?4)",params![i,role,hidden,undone]).unwrap();
    }
    let r = rows(&c, "line:x").unwrap();
    assert_eq!(r.iter().map(|r| r.id).collect::<Vec<_>>(), vec![1, 2]);
    c.execute(
        "UPDATE session_messages SET content=?1 WHERE id=1",
        ["x".repeat(MAX_BYTES + 1)],
    )
    .unwrap();
    assert!(rows(&c, "line:x").is_err());
}

#[test]
fn restricted_history_includes_failure_notice_but_not_other_hidden_or_revoked_rows() {
    let c = db();
    session(&c, "line:failed", "channel", "", "2026-10-24T12:00:00Z");
    let text = crate::channel_reply::TurnFailureReason::Timeout.text(None);
    for (id, notice, undone) in [(1, "turn_failure", None), (2, "private", None), (3, "turn_failure", Some("revoked"))] {
        c.execute("INSERT INTO session_messages(id,session_id,role,content,tokens,timestamp,hidden,notice_kind,undone_at)
            VALUES (?1,'line:failed','assistant',?2,0,'2026-10-24T12:00:00Z',1,?3,?4)", params![id,text,notice,undone]).unwrap();
    }
    assert!(rows(&c, "line:failed").unwrap().is_empty());
    let stored = conversation_rows(&c, "line:failed").unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].notice_kind.as_deref(), Some("turn_failure"));
    assert_eq!(stored[0].message.content, text);
}

#[test]
fn own_channel_sql_cutoff_preserves_microseconds_offsets_and_legacy_timestamps() {
    let c = db();
    let since = "2026-12-02T01:00:00.123456Z";
    for (id, stamp) in [
        (1, "2026-12-02T01:00:00.123455Z"),
        (2, "2026-12-02T09:00:00.123456+08:00"),
        (3, "2026-12-02T01:00:00.123457Z"),
        (4, "2026-12-02 01:00:00"),
        (5, "2026-12-02 01:00:01"),
        (6, "2026-12-02T00:59:59.999999-01:00"),
    ] {
        c.execute("INSERT INTO session_messages(id,session_id,role,content,tokens,timestamp) VALUES (?1,'telegram:123','user','text',0,?2)", params![id,stamp]).unwrap();
    }
    let rows = conversation_rows_since(&c, "telegram:123", since).unwrap();
    assert_eq!(rows.iter().map(|row| row.id).collect::<Vec<_>>(), [2,3,5,6]);
    assert_eq!(conversation_turns(&c, "telegram:123", Some(since)).unwrap(), 4);
    assert_eq!(conversation_turns(&c, "telegram:123", None).unwrap(), 6);
    assert!(conversation_rows_since(&c, "telegram:123", "invalid").is_err());
    // Bad stored timestamps exclude only that row; the cutoff remains valid.
    // This lightweight schema also permits NULL, unlike the production table.
    for stamp in [Some("invalid"), Some(""), None] {
        c.execute("UPDATE session_messages SET timestamp=?1 WHERE id=1", [stamp]).unwrap();
        let rows = conversation_rows_since(&c, "telegram:123", since).unwrap();
        assert_eq!(rows.iter().map(|row| row.id).collect::<Vec<_>>(), [2,3,5,6]);
        assert_eq!(conversation_turns(&c, "telegram:123", Some(since)).unwrap(), 4);
    }
}

#[test]
fn own_channel_sql_cutoff_precedes_row_and_content_caps_and_filters_notices() {
    let c = db();
    c.execute_batch("WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<20001)
        INSERT INTO session_messages(session_id,role,content,tokens,timestamp)
        SELECT 'telegram:123','user','old',0,'2026-12-01 00:00:00' FROM n;").unwrap();
    c.execute("UPDATE session_messages SET content=?1 WHERE id=1", ["x".repeat(MAX_BYTES+1)]).unwrap();
    let since = "2026-12-02T00:00:00Z";
    for (notice, hidden, undone) in [(None, 0, None), (Some("reminder"), 0, None),
        (Some("turn_failure"), 1, None), (Some("private"), 1, None), (None, 0, Some("revoked"))] {
        c.execute("INSERT INTO session_messages(session_id,role,content,tokens,timestamp,notice_kind,hidden,undone_at) VALUES ('telegram:123','assistant','新內容',0,?1,?2,?3,?4)",
            params![since,notice,hidden,undone]).unwrap();
    }
    let rows = conversation_rows_since(&c, "telegram:123", since).unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[1].notice_kind.as_deref(), Some("reminder"));
    assert_eq!(rows[2].notice_kind.as_deref(), Some("turn_failure"));
    assert_eq!(conversation_turns(&c, "telegram:123", Some(since)).unwrap(), 3);
    assert!(conversation_rows(&c, "telegram:123").is_err());
}
