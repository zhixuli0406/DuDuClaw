use super::*;

const SINCE: &str = "2026-01-01T00:00:00.123456Z";

fn origin(conn: &Connection, store: &str, id: &str, agent: &str, session: &str, at: &str) {
    conn.execute("INSERT INTO memory_origins(memory_store,memory_id,agent_id,source_kind,
        source_session,source_message,source_observed_at,role,created_at)
        VALUES (?1,?2,?3,'channel_message',?4,?4,?5,'direct',?5)",
        params![store, id, agent, session, at]).unwrap();
}

fn memory(conn: &Connection, id: &str, agent: &str) {
    conn.execute("INSERT INTO memories(id,agent_id,content,timestamp) VALUES (?1,?2,?1,?3)",
        params![id, agent, SINCE]).unwrap();
}

#[test]
fn conversation_lineage_filters_sources_cutoff_versions_and_mixed_lineage_in_sql() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("memory.db");
    drop(crate::SqliteMemoryEngine::new(&path).unwrap());
    let conn = Connection::open(&path).unwrap();
    for (id, session, at) in [
        ("current", "telegram:123", SINCE),
        ("before", "telegram:123", "2026-01-01T00:00:00.123455Z"),
        ("offset", "telegram:123", "2026-01-01T08:00:00.123456+08:00"),
        ("invalid", "telegram:123", "not-a-time"),
        ("other", "telegram:456", SINCE),
        ("group", "telegram:-123", SINCE),
        ("web", "webchat:own", SINCE),
        ("mixed", "telegram:123", SINCE),
        ("mixed-before", "telegram:123", SINCE),
        ("quarantined", "telegram:123", SINCE),
        ("expired", "telegram:123", SINCE),
        ("superseded", "telegram:123", SINCE),
        ("future", "telegram:123", SINCE),
    ] {
        memory(&conn, id, "sales");
        origin(&conn, "memories", id, "sales", session, at);
    }
    origin(&conn, "memories", "mixed", "sales", "telegram:456", SINCE);
    // A second source within the same session still must meet the cutoff.
    conn.execute("INSERT INTO memory_origins SELECT memory_store,memory_id,agent_id,source_kind,
        source_session,'earlier',source_seq,'2026-01-01T00:00:00.123455Z',source_hash,role,
        via_memory_id,created_at FROM memory_origins WHERE memory_id='mixed-before'", []).unwrap();
    conn.execute("UPDATE memories SET quarantined=1 WHERE id='quarantined'", []).unwrap();
    conn.execute("UPDATE memories SET valid_until=?1 WHERE id='expired'", [SINCE]).unwrap();
    conn.execute("UPDATE memories SET superseded_by='new' WHERE id='superseded'", []).unwrap();
    conn.execute("UPDATE memories SET valid_from='2099-01-01T00:00:00Z' WHERE id='future'", []).unwrap();
    memory(&conn, "namespace", "other-agent");
    origin(&conn, "memories", "namespace", "other-agent", "telegram:123", SINCE);
    memory(&conn, "untracked", "sales");
    conn.execute("INSERT INTO key_facts(id,agent_id,fact,timestamp) VALUES ('current','sales','key fact',?1)", [SINCE]).unwrap();
    origin(&conn, "key_facts", "current", "sales", "telegram:123", SINCE);
    let sources = vec![ConversationSource { agent_id: "sales".into(), session: "telegram:123".into(),
        channel: "telegram".into(), since: SINCE.into() }];
    let before_bytes = std::fs::read(&path).unwrap();
    let rows = list_current(&path, &sources, None, 50).unwrap();
    assert_eq!(rows.iter().map(|r| (r.cursor.store.as_str(), r.cursor.id.as_str())).collect::<Vec<_>>(),
        vec![("memories", "offset"), ("memories", "current"), ("key_facts", "current")]);
    assert!(rows.iter().all(|r| r.channel == "telegram" && r.agent_id == "sales"));
    let first = list_current(&path, &sources, None, 1).unwrap();
    let rest = list_current(&path, &sources, Some(&first[0].cursor), 50).unwrap();
    assert_eq!(rest.len(), 2);
    assert_eq!(rest[1].content, "key fact");
    assert_eq!(std::fs::read(&path).unwrap(), before_bytes);
    assert_eq!(conn.query_row("SELECT SUM(access_count) FROM memories", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
}

#[test]
fn conversation_lineage_missing_schema_and_invalid_bounds_fail_without_creating_database() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("absent.db");
    let source = ConversationSource { agent_id: "sales".into(), session: "telegram:123".into(),
        channel: "telegram".into(), since: SINCE.into() };
    assert!(list_current(&path, &[source.clone()], None, 1).is_err());
    assert!(!path.exists());
    let conn = Connection::open(&path).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    assert!(list_current(&path, &[source.clone()], None, 1).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert!(list_current(&path, &vec![source.clone(); MAX_CONVERSATION_SOURCES + 1], None, 1).is_err());
    assert!(list_current(&path, &[source], None, 52).is_err());
    assert_eq!(conn.query_row("SELECT COUNT(*) FROM sqlite_master", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
}
