//! RM-195: Rust-projected, lowercase masked text; never consults the vault.
//!
//! Writers project inside their existing transaction. Persistent SQL-only
//! triggers invalidate content changes, queue ids, and remove deleted rows on
//! EVERY connection (including older binaries and maintenance connections).
//! No connection-local scalar function is required. Search drains pending ids
//! in bounded transactions, then checks readiness in its own read snapshot.

use duduclaw_core::error::{DuDuClawError, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};

const BATCH: usize = 256;

pub(crate) fn error(e: impl std::fmt::Display) -> DuDuClawError {
    DuDuClawError::Memory(format!("display search index: {e}"))
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS memories_display (
    rowid INTEGER PRIMARY KEY,
    memory_id TEXT NOT NULL UNIQUE,
    masked_text TEXT NOT NULL
);
CREATE VIRTUAL TABLE IF NOT EXISTS memories_display_fts USING fts5(
    masked_text, tokenize='trigram case_sensitive 1'
);
CREATE TABLE IF NOT EXISTS memories_display_dirty (memory_id TEXT PRIMARY KEY NOT NULL);
CREATE TABLE IF NOT EXISTS memories_display_state (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    version INTEGER NOT NULL,
    ready INTEGER NOT NULL
);
INSERT INTO memories_display_state VALUES (1, 2, 0)
    ON CONFLICT(singleton) DO NOTHING;
CREATE TRIGGER IF NOT EXISTS memories_display_project_insert AFTER INSERT ON memories_display BEGIN
    -- A newly allocated projection key may have an orphan from a partial index.
    DELETE FROM memories_display_fts WHERE rowid = new.rowid;
    INSERT INTO memories_display_fts(rowid, masked_text) VALUES (new.rowid, new.masked_text);
END;
CREATE TRIGGER IF NOT EXISTS memories_display_project_delete AFTER DELETE ON memories_display BEGIN
    DELETE FROM memories_display_fts WHERE rowid = old.rowid;
END;
CREATE TRIGGER IF NOT EXISTS memories_display_insert AFTER INSERT ON memories BEGIN
    DELETE FROM memories_display WHERE memory_id = new.id;
    INSERT INTO memories_display_dirty(memory_id) VALUES (new.id)
        ON CONFLICT(memory_id) DO NOTHING;
END;
CREATE TRIGGER IF NOT EXISTS memories_display_update AFTER UPDATE OF content, id ON memories BEGIN
    DELETE FROM memories_display WHERE memory_id IN (old.id, new.id);
    DELETE FROM memories_display_dirty WHERE memory_id = old.id;
    INSERT INTO memories_display_dirty(memory_id) VALUES (new.id)
        ON CONFLICT(memory_id) DO NOTHING;
END;
CREATE TRIGGER IF NOT EXISTS memories_display_delete AFTER DELETE ON memories BEGIN
    DELETE FROM memories_display WHERE memory_id = old.id;
    DELETE FROM memories_display_dirty WHERE memory_id = old.id;
END;
";

/// Refresh one actual stored row, on the writer's connection and transaction.
/// Call after inserting/updating `memories`; input is an id, never vault text.
pub fn sync_row(conn: &Connection, id: &str) -> Result<()> {
    sync_row_in(conn, id, "main")
}

/// Cross-database reassignment uses the already attached destination.
pub(crate) fn sync_attached_row(conn: &Connection, id: &str) -> Result<()> {
    sync_row_in(conn, id, "hdst")
}

fn sync_row_in(conn: &Connection, id: &str, schema: &str) -> Result<()> {
    if conn.is_autocommit() {
        return Err(error("projection requires the memory write transaction"));
    }
    // `schema` is one of the two internal constants above, never caller input.
    let row: Option<String> = conn.query_row(
        &format!("SELECT content FROM {schema}.memories WHERE id = ?1"),
        [id], |r| r.get(0),
    ).optional().map_err(error)?;
    conn.execute(&format!("DELETE FROM {schema}.memories_display WHERE memory_id = ?1"), [id])
        .map_err(error)?;
    if let Some(content) = row {
        let text = duduclaw_core::redaction_text::text_for_display_search(&content).to_lowercase();
        conn.execute(
            &format!("INSERT INTO {schema}.memories_display(memory_id, masked_text) VALUES (?1, ?2)"),
            params![id, text],
        ).map_err(error)?;
    }
    conn.execute(&format!("DELETE FROM {schema}.memories_display_dirty WHERE memory_id = ?1"), [id])
        .map_err(error)?;
    Ok(())
}

/// Called AFTER the engine schema transaction commits. Each batch commits on
/// its own: interrupted backfills resume by inspecting missing rows/FTS rows.
/// Any failure aborts engine opening; ready stays false until recovery succeeds.
pub(crate) fn initialize(conn: &Connection) -> Result<()> {
    crate::secure_delete::initialize_state(conn)?;
    crate::secure_delete::retry_pending(conn)?;
    // Reprojection deletes the old, potentially leaky projection as well.
    crate::secure_delete::with_secure_delete(conn, || initialize_projection(conn))?;
    crate::secure_delete::cleanup_legacy(conn)
}

fn initialize_projection(conn: &Connection) -> Result<()> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate).map_err(error)?;
    tx.execute_batch(SCHEMA).map_err(error)?;
    crate::secure_delete::enable_fts(&tx, &["memories_display_fts"])?;
    // Version 1 skipped nested valid tokens. Queue every old projection once;
    // version 2 + dirty ids persist across interrupted, bounded backfills.
    tx.execute("INSERT INTO memories_display_dirty(memory_id)
                SELECT id FROM memories WHERE EXISTS (
                    SELECT 1 FROM memories_display_state WHERE singleton = 1 AND version < 2)
                ON CONFLICT(memory_id) DO NOTHING", []).map_err(error)?;
    tx.execute("UPDATE memories_display_state SET version = 2, ready = 0
                WHERE singleton = 1 AND version < 2", []).map_err(error)?;
    // RPC callers may open an engine per search. A completed index must not
    // walk/project all content again on every open. Counts detect missing or
    // partially copied tables; normal writes are covered by persistent triggers.
    let healthy: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM memories_display_state
                       WHERE singleton = 1 AND version = 2 AND ready = 1)
         AND NOT EXISTS(SELECT 1 FROM memories_display_dirty)
         AND (SELECT count(*) FROM memories) = (SELECT count(*) FROM memories_display)
         AND (SELECT count(*) FROM memories_display) = (SELECT count(*) FROM memories_display_fts)",
        [], |r| r.get(0),
    ).map_err(error)?;
    if healthy { return tx.commit().map_err(error); }
    tx.execute("UPDATE memories_display_state SET ready = 0 WHERE singleton = 1", [])
        .map_err(error)?;
    tx.commit().map_err(error)?;

    // Keyset pagination bounds projection work and avoids rescanning each prefix.
    let mut cursor: Option<i64> = None;
    loop {
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate).map_err(error)?;
        let rows: Vec<(i64, String, bool)> = {
            let after = if cursor.is_some() { "WHERE m.rowid > ?1" } else { "" };
            let sql = format!(
                "SELECT m.rowid, m.id,
                        (d.rowid IS NULL OR f.rowid IS NULL
                         OR f.masked_text != d.masked_text
                         OR EXISTS (SELECT 1 FROM memories_display_dirty q WHERE q.memory_id = m.id))
                 FROM memories m
                 LEFT JOIN memories_display d ON d.memory_id = m.id
                 LEFT JOIN memories_display_fts f ON f.rowid = d.rowid
                 {after} ORDER BY m.rowid LIMIT ?2",
            );
            let mut stmt = tx.prepare(&sql).map_err(error)?;
            let mapped = stmt.query_map(params![cursor, BATCH as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .map_err(error)?;
            mapped.collect::<rusqlite::Result<_>>().map_err(error)?
        };
        for (_, id, needs_sync) in &rows {
            if *needs_sync { sync_row(&tx, id)?; }
        }
        tx.commit().map_err(error)?;
        if let Some((last, _, _)) = rows.last() { cursor = Some(*last); } else { break; }
    }
    // Orphans are also removed in bounded transactions, including partial FTS.
    loop {
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate).map_err(error)?;
        let removed = tx.execute(
            "DELETE FROM memories_display WHERE rowid IN (
             SELECT d.rowid FROM memories_display d LEFT JOIN memories m ON m.id = d.memory_id
             WHERE m.id IS NULL LIMIT ?1)", [BATCH as i64],
        ).map_err(error)?;
        let fts_removed = tx.execute(
            "DELETE FROM memories_display_fts WHERE rowid IN (
             SELECT f.rowid FROM memories_display_fts f LEFT JOIN memories_display d ON d.rowid = f.rowid
             WHERE d.rowid IS NULL LIMIT ?1)", [BATCH as i64],
        ).map_err(error)?;
        tx.commit().map_err(error)?;
        if removed == 0 && fts_removed == 0 { break; }
    }
    drain_pending(conn)?;
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate).map_err(error)?;
    // A concurrent ordinary writer is safe: its pending ids are checked by search.
    tx.execute("UPDATE memories_display_state SET version = 2, ready = 1 WHERE singleton = 1", [])
        .map_err(error)?;
    tx.commit().map_err(error)
}

/// Catch writes from raw SQLite connections without ever accepting stale hits.
pub(crate) fn drain_pending(conn: &Connection) -> Result<()> {
    loop {
        let pending: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM memories_display_dirty)", [], |r| r.get(0),
        ).map_err(error)?;
        if !pending { return Ok(()); }
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate).map_err(error)?;
        let ids: Vec<String> = {
            let mut stmt = tx.prepare("SELECT memory_id FROM memories_display_dirty LIMIT ?1").map_err(error)?;
            let mapped = stmt.query_map([BATCH as i64], |r| r.get(0)).map_err(error)?;
            mapped.collect::<rusqlite::Result<_>>().map_err(error)?
        };
        for id in ids { sync_row(&tx, &id)?; }
        tx.commit().map_err(error)?;
    }
}

/// Must be checked inside the SAME read transaction as the candidate query.
/// A writer racing the drain causes an explicit retryable error, never misses.
pub(crate) fn require_ready(conn: &Connection) -> Result<()> {
    let ready: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM memories_display_state
                       WHERE singleton = 1 AND version = 2 AND ready = 1)
         AND NOT EXISTS(SELECT 1 FROM memories_display_dirty)", [], |r| r.get(0),
    ).map_err(error)?;
    if !ready { return Err(DuDuClawError::MemoryIndexNotReady); }
    Ok(())
}

/// SQLite FTS strings, not operators; Rust verification remains authoritative.
pub(crate) fn match_expression(terms: &[&str]) -> String {
    terms.iter().filter(|term| term.chars().count() >= 3 && !term.contains('\0'))
        .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
        .collect::<Vec<_>>().join(" AND ")
}

/// Typed readiness classification for callers; SQL messages are never inspected.
pub fn is_not_ready(error: &DuDuClawError) -> bool {
    matches!(error, DuDuClawError::MemoryIndexNotReady)
}
