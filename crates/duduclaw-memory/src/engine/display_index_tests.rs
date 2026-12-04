//! Equivalence and lifecycle coverage for RM-195's masked index.
use super::*;
use crate::display_index;
use crate::lineage::{test_support as fixture, Provenance};
use duduclaw_core::types::MemoryLayer;

const HASH: &str = "a3f9b2c10123abcd0123abcda3f9b2c1";
const AGENT: &str = "display-agent";

fn entry(id: &str, text: &str) -> MemoryEntry {
    MemoryEntry {
        id: id.into(), agent_id: AGENT.into(), content: text.into(),
        timestamp: "2026-01-01T00:00:00Z".parse().unwrap(), tags: vec![],
        embedding: None, layer: MemoryLayer::Episodic, importance: 5.0,
        access_count: 0, last_accessed: None, source_event: "mcp_internal".into(),
    }
}

fn ids(rows: Vec<MemoryEntry>) -> Vec<String> {
    rows.into_iter().map(|row| row.id).collect()
}

// The old implementation: project ALL eligible rows, then substring match,
// score, stable id tie-break, and top limit. No index helpers are used here.
async fn reference(
    engine: &SqliteMemoryEngine, query: &str, limit: usize, scope: RowScope<'_>,
) -> Vec<String> {
    let query = query.chars().take(500).collect::<String>().to_lowercase();
    let terms: Vec<_> = query.split_whitespace().collect();
    if limit == 0 || terms.is_empty() || query.contains("<redact:") { return vec![]; }
    let conn = engine.conn.lock().await;
    let now = Utc::now();
    let stamp = now.to_rfc3339();
    let session = scope.session();
    let sql = format!(
        "SELECT {} FROM memories m WHERE agent_id = ?1 AND quarantined = 0
         AND (valid_until IS NULL OR valid_until > ?2){} ORDER BY m.id",
        SqliteMemoryEngine::SELECT_COLS, scope.and_visible("m", "?3"),
    );
    let mut bound: Vec<&dyn rusqlite::ToSql> = vec![&AGENT, &stamp];
    if scope.is_scoped() { bound.push(&session); }
    let mut stmt = conn.prepare(&sql).unwrap();
    let rows = stmt.query_map(bound.as_slice(), SqliteMemoryEngine::row_to_entry).unwrap();
    let mut matches = Vec::new();
    for row in rows {
        let row = row.unwrap();
        let text = duduclaw_core::redaction_text::text_for_display_search(&row.content).to_lowercase();
        if terms.iter().all(|term| text.contains(*term)) {
            let score = SqliteMemoryEngine::base_relevance_score(&row, now, &engine.retrieval_weights);
            matches.push((score, row.id));
        }
    }
    matches.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    matches.truncate(limit);
    matches.into_iter().map(|(_, id)| id).collect()
}

async fn assert_synced(engine: &SqliteMemoryEngine) {
    let conn = engine.conn.lock().await;
    let missing: i64 = conn.query_row(
        "SELECT count(*) FROM memories m LEFT JOIN memories_display d ON d.memory_id = m.id
         LEFT JOIN memories_display_fts f ON f.rowid = d.rowid
         WHERE d.rowid IS NULL OR f.rowid IS NULL OR f.masked_text != d.masked_text",
        [], |r| r.get(0),
    ).unwrap();
    assert_eq!(missing, 0);
    for table in ["memories_display", "memories_display_fts", "memories_display_dirty"] {
        let count: i64 = conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0)).unwrap();
        let expected = if table == "memories_display_dirty" { 0 } else {
            conn.query_row("SELECT count(*) FROM memories", [], |r| r.get::<_, i64>(0)).unwrap()
        };
        assert_eq!(count, expected, "{table}");
    }
    let mut stmt = conn.prepare("SELECT m.content, d.masked_text FROM memories m JOIN memories_display d ON d.memory_id = m.id").unwrap();
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).unwrap();
    for row in rows {
        let (content, masked) = row.unwrap();
        assert_eq!(masked, duduclaw_core::redaction_text::text_for_display_search(&content).to_lowercase());
    }
}

#[tokio::test]
async fn masked_index_matches_reference_scan_and_scope() {
    let engine = SqliteMemoryEngine::in_memory().unwrap();
    let token = format!("<REDACT:CREDENTIALCAT:{HASH}>");
    let texts = vec![
        "中文測試東京 MixedCASE".into(), "中文 other 中".into(),
        format!("before{token}after {token}{token} publicneedle"),
        "İSTANBUL ΣΟΣ Straße e\u{301} 🦀東京".into(),
        "a\"b a*b AND OR NOT abc:def [xyz]".into(),
        "nul\0needle abc\0def x\0y".into(),
        "<REDACT:EMAIL:short> malformed".into(),
    ];
    for (i, text) in texts.iter().enumerate() {
        engine.store(AGENT, entry(&format!("fixture-{i}"), text)).await.unwrap();
    }
    for (id, agent, meta) in [
        ("quarantined", AGENT, TemporalMeta { quarantined: true, ..Default::default() }),
        ("expired", AGENT, TemporalMeta { valid_until: Some("2000-01-01T00:00:00Z".parse().unwrap()), ..Default::default() }),
        ("other-agent", "other", TemporalMeta::default()),
    ] {
        engine.store_temporal(agent, entry(id, "中文測試 publicneedle"), meta, Provenance::test_only()).await.unwrap();
    }
    for (id, session) in [("same-chat", "chat-a"), ("foreign-chat", "chat-b")] {
        let mut row = entry(id, "中文測試 publicneedle");
        row.source_event = "conversation_distill".into();
        engine.store_temporal(AGENT, row, TemporalMeta::default(),
            Provenance::source(fixture::msg(session, 1))).await.unwrap();
    }
    let mut imported = entry("imported", "中文測試 publicneedle");
    imported.source_event = "migration-fixture".into();
    engine.store_temporal(AGENT, imported, TemporalMeta::default(),
        Provenance::source(crate::lineage::SourceRef::import_item("archive", b"display", Utc::now())))
        .await.unwrap();
    // More hits than legacy candidate caps; the best score is at the end.
    for i in 0..300 {
        let mut row = entry(&format!("crowd-{i:03}"), "publicneedle 中");
        row.importance = if i == 299 { 10.0 } else { 1.0 };
        engine.store(AGENT, row).await.unwrap();
    }
    let long_query = format!("{}ignored", "中".repeat(500));
    engine.store(AGENT, entry("long", &"中".repeat(500))).await.unwrap();
    for scope in [RowScope::All, RowScope::Conversation(Some("chat-a")), RowScope::Conversation(None)] {
        for query in ["中", "中文", "中文測", "中文測試", "東京", "MIXEDcase", "中 publicneedle",
            "before after", "beforeafter", "credentialcat", HASH, "a3f9", "publicneedle b2c1",
            "a\"b", "a*b", "AND", "abc:def", "[xyz]", "İSTANBUL", "ΣΟΣ", "Straße",
            "e\u{301}", "🦀東京", "needle", "abc\0def", "x\0y", "\0", "EMAIL",
            " \t\n", "", "<REDACT:", &long_query] {
            for limit in [0, 1, 4, 1000] {
                let actual = ids(engine.search_display_scoped(AGENT, query, limit, scope).await.unwrap());
                assert_eq!(actual, reference(&engine, query, limit, scope).await,
                    "query={query:?}, limit={limit}, scope={scope:?}");
            }
        }
    }
    assert_eq!(ids(engine.search_display(AGENT, "publicneedle", 1).await.unwrap()), ["crowd-299"]);
    assert!(engine.search_display(AGENT, "credentialcat", 10).await.unwrap().is_empty());
    assert_synced(&engine).await;
}

#[tokio::test]
async fn masked_index_store_update_delete_and_rollback() {
    let engine = SqliteMemoryEngine::in_memory().unwrap();
    let token = format!("<REDACT:CREDENTIALCAT:{HASH}>");
    engine.store(AGENT, entry("row", &format!("before{token}after"))).await.unwrap();
    assert_synced(&engine).await;
    engine.update_content(AGENT, "row", &format!("updated{token}{token}suffix")).await.unwrap();
    assert_synced(&engine).await;
    {
        let conn = engine.conn.lock().await;
        for table in ["memories_display", "memories_display_fts"] {
            let text: String = conn.query_row(&format!("SELECT masked_text FROM {table}"), [], |r| r.get(0)).unwrap();
            assert_eq!(text, "updated  suffix");
            assert!(!text.contains("<redact:") && !text.contains("credentialcat"));
            assert!(!text.as_bytes().windows(32).any(|w| w.iter().all(u8::is_ascii_hexdigit)));
        }
        conn.execute_batch("CREATE TRIGGER fail_projection BEFORE INSERT ON memories_display
                            BEGIN SELECT RAISE(ABORT, 'test projection failure'); END;").unwrap();
    }
    assert!(engine.update_content(AGENT, "row", "should rollback").await.is_err());
    assert_synced(&engine).await;
    assert_eq!(ids(engine.search_display(AGENT, "updated", 10).await.unwrap()), ["row"]);
    {
        let conn = engine.conn.lock().await;
        conn.execute_batch("DROP TRIGGER fail_projection").unwrap();
    }
    assert!(engine.forget(AGENT, "row").await.unwrap());
    assert_synced(&engine).await;
    assert!(engine.search_display(AGENT, "updated", 10).await.unwrap().is_empty());
}

#[tokio::test]
async fn masked_index_supersession_and_forget_source() {
    let engine = SqliteMemoryEngine::in_memory().unwrap();
    let old = fixture::put(&engine, "olderneedle", fixture::triple("user", "likes", "old"),
        fixture::src(fixture::msg("chat", 1))).await;
    let new = fixture::put(&engine, "newerneedle", fixture::triple("user", "likes", "new"),
        fixture::src(fixture::msg("chat", 2))).await;
    assert_synced(&engine).await;
    assert!(engine.search_display(fixture::AGENT, "olderneedle", 10).await.unwrap().is_empty());
    assert_eq!(ids(engine.search_display(fixture::AGENT, "newerneedle", 10).await.unwrap()), [new.clone()]);
    fixture::forget(&engine, &fixture::by_message("chat", &["m:2"])).await;
    assert!(!fixture::exists(&engine, &new).await);
    assert!(fixture::exists(&engine, &old).await);
    assert_synced(&engine).await;
    assert!(engine.search_display(fixture::AGENT, "newerneedle", 10).await.unwrap().is_empty());
}

#[tokio::test]
async fn masked_index_backfill_partial_repair_and_failure_is_explicit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy.db");
    {
        let conn = Connection::open(&path).unwrap();
        // The pre-index schema, with no projection table or triggers.
        SqliteMemoryEngine::init_tables(&conn).unwrap();
        let tx = conn.unchecked_transaction().unwrap();
        for i in 0..600 {
            tx.execute("INSERT INTO memories(id, agent_id, content, timestamp) VALUES (?1, ?2, ?3, '2026-01-01T00:00:00Z')",
                params![format!("legacy-{i}"), AGENT, format!("backfillneedle <REDACT:EMAIL:{HASH}>")]).unwrap();
        }
        tx.commit().unwrap();
    }
    let engine = SqliteMemoryEngine::new(&path).unwrap();
    assert_synced(&engine).await;
    assert_eq!(engine.search_display(AGENT, "backfillneedle", 1000).await.unwrap().len(), 600);
    {
        let conn = engine.conn.lock().await;
        conn.execute_batch("CREATE TRIGGER fail_backfill BEFORE INSERT ON memories_display WHEN new.memory_id = 'legacy-299'
            BEGIN SELECT RAISE(ABORT, 'test backfill failure'); END;").unwrap();
        display_index::initialize(&conn).unwrap(); // Healthy reopen does not reproject.
        conn.execute("DELETE FROM memories_display", []).unwrap();
        assert!(display_index::initialize(&conn).is_err());
        let count: i64 = conn.query_row("SELECT count(*) FROM memories_display", [], |r| r.get(0)).unwrap();
        assert_eq!(count, 256, "completed batches survive; failing batch rolls back");
    }
    assert!(engine.search_display(AGENT, "backfillneedle", 10).await.is_err());
    {
        let conn = engine.conn.lock().await;
        conn.execute_batch("DROP TRIGGER fail_backfill").unwrap();
        display_index::initialize(&conn).unwrap();
        // A partial FTS index can contain an orphan at the next projection key.
        conn.execute("INSERT INTO memories_display_fts(rowid, masked_text)
                      SELECT max(rowid) + 1, 'orphanneedle' FROM memories_display", []).unwrap();
        let tx = conn.unchecked_transaction().unwrap();
        display_index::sync_row(&tx, "legacy-0").unwrap();
        tx.commit().unwrap();
        let orphans: i64 = conn.query_row(
            "SELECT count(*) FROM memories_display_fts f
             LEFT JOIN memories_display d ON d.rowid = f.rowid WHERE d.rowid IS NULL",
            [], |r| r.get(0),
        ).unwrap();
        assert_eq!(orphans, 0);
        // Simulate missing FTS rows and a missing table, with a ready marker.
        conn.execute("DELETE FROM memories_display_fts WHERE rowid = (SELECT min(rowid) FROM memories_display)", []).unwrap();
        display_index::initialize(&conn).unwrap();
        conn.execute_batch("DROP TABLE memories_display_fts").unwrap();
        display_index::initialize(&conn).unwrap();
        display_index::initialize(&conn).unwrap();
    }
    assert_synced(&engine).await;
}

#[tokio::test]
async fn masked_index_raw_connection_invalidates_without_sql_functions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shared.db");
    let engine = SqliteMemoryEngine::new(&path).unwrap();
    engine.store(AGENT, entry("external", "oldneedle")).await.unwrap();
    let writer = Connection::open(&path).unwrap();
    writer.execute("UPDATE memories SET content = ?1 WHERE id = 'external'",
        [format!("freshneedle <REDACT:EMAIL:{HASH}>")]).unwrap();
    {
        let conn = engine.conn.lock().await;
        assert!(display_index::require_ready(&conn).is_err());
    }
    assert!(engine.search_display(AGENT, "oldneedle", 10).await.unwrap().is_empty());
    assert_eq!(ids(engine.search_display(AGENT, "freshneedle", 10).await.unwrap()), ["external"]);
    assert_synced(&engine).await;
    writer.execute("INSERT OR REPLACE INTO memories(id, agent_id, content, timestamp)
                    VALUES ('external', ?1, 'replacementneedle', '2026-01-01T00:00:00Z')", [AGENT]).unwrap();
    assert!(engine.search_display(AGENT, "freshneedle", 10).await.unwrap().is_empty());
    assert_eq!(ids(engine.search_display(AGENT, "replacementneedle", 10).await.unwrap()), ["external"]);
    assert_synced(&engine).await;
    writer.execute("DELETE FROM memories WHERE id = 'external'", []).unwrap();
    assert_synced(&engine).await;
}

#[tokio::test]
async fn masked_index_survives_memory_rowid_renumbering_and_vacuum() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vacuum.db");
    let engine = SqliteMemoryEngine::new(&path).unwrap();
    for i in 0..6 {
        engine.store(AGENT, entry(&format!("original-{i}"), &format!("vacuumneedle original{i}")))
            .await.unwrap();
    }
    let writer = Connection::open(&path).unwrap();
    writer.execute("DELETE FROM memories WHERE id IN ('original-0', 'original-1')", []).unwrap();
    // Explicitly compact rowids: VACUUM is allowed, but not required, to renumber them.
    writer.execute("UPDATE memories SET rowid = rowid - 2", []).unwrap();
    writer.execute_batch("VACUUM").unwrap();
    let (memory_rowid, display_rowid): (i64, i64) = writer.query_row(
        "SELECT m.rowid, d.rowid FROM memories m JOIN memories_display d ON d.memory_id = m.id
         WHERE m.id = 'original-5'", [], |r| Ok((r.get(0)?, r.get(1)?)),
    ).unwrap();
    assert_eq!((memory_rowid, display_rowid), (4, 6));
    assert_synced(&engine).await;
    // New memories reuse source rowids 5 and 6, still owned by surviving projections.
    for i in 0..3 {
        engine.store(AGENT, entry(&format!("new-{i}"), &format!("vacuumneedle new{i}")))
            .await.unwrap();
    }
    for scope in [RowScope::All, RowScope::Conversation(None)] {
        for query in ["vacuumneedle", "original2", "original3", "original4", "original5",
            "new0", "new1", "new2"] {
            let actual = ids(engine.search_display_scoped(AGENT, query, 100, scope).await.unwrap());
            let expected = reference(&engine, query, 100, scope).await;
            assert!(!expected.is_empty(), "query={query}");
            assert_eq!(actual, expected, "query={query}, scope={scope:?}");
        }
    }
    assert_synced(&engine).await;
    {
        let conn = engine.conn.lock().await;
        display_index::initialize(&conn).unwrap();
    }
    assert_synced(&engine).await;
}
