//! Persistent FTS erasure policy and once-only cleanup of legacy segments.
use duduclaw_core::error::{DuDuClawError, Result};
use rusqlite::{Connection, Transaction, TransactionBehavior};

pub(crate) const FTS_TABLES: &[&str] = &["memories_fts", "key_facts_fts", "memories_display_fts"];

fn error(e: impl std::fmt::Display) -> DuDuClawError {
    DuDuClawError::Memory(format!("memory secure deletion: {e}"))
}

pub(crate) fn restore_secure_delete(conn: &Connection, previous: i64) -> Result<()> {
    let mode = match previous {
        0 => "OFF",
        1 => "ON",
        2 => "FAST",
        other => return Err(error(format!("unsupported secure_delete mode: {other}"))),
    };
    conn.pragma_update(None, "secure_delete", mode).map_err(error)
}

pub(crate) fn enable_fts(conn: &Connection, tables: &[&str]) -> Result<()> {
    if rusqlite::version_number() < 3_042_000 {
        return Err(error("SQLite >= 3.42.0 with FTS5 secure-delete is required"));
    }
    for table in tables {
        // Names are internal constants, never caller input. Persisted in _config.
        conn.execute(&format!("INSERT INTO {table}({table}, rank) VALUES('secure-delete', 1)"), [])
            .map_err(|e| error(format!("cannot enable FTS5 secure-delete on {table}: {e}")))?;
    }
    Ok(())
}

pub(crate) fn with_secure_delete<T>(conn: &Connection, work: impl FnOnce() -> Result<T>) -> Result<T> {
    let previous: i64 = conn.query_row("PRAGMA secure_delete", [], |r| r.get(0)).map_err(error)?;
    conn.pragma_update(None, "secure_delete", "ON").map_err(error)?;
    let result = work();
    let restored = restore_secure_delete(conn, previous);
    match (result, restored) {
        (Err(work), Err(restore)) => Err(error(format!("{work}; restoring policy failed: {restore}"))),
        (Err(e), _) | (_, Err(e)) => Err(e),
        (Ok(value), Ok(())) => Ok(value),
    }
}

/// Run only after projection backfill. Mark success AFTER the checkpoint so
/// interrupted or busy checkpoints retry on open instead of claiming completion.
pub(crate) fn cleanup_legacy(conn: &Connection) -> Result<()> {
    conn.execute_batch("CREATE TABLE IF NOT EXISTS memory_fts_erasure_state (
        singleton INTEGER PRIMARY KEY CHECK(singleton = 1), version INTEGER NOT NULL
    )").map_err(error)?;
    let done: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM memory_fts_erasure_state WHERE singleton = 1 AND version = 1)",
        [], |r| r.get(0),
    ).map_err(error)?;
    if done { return Ok(()); }
    with_secure_delete(conn, || {
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate).map_err(error)?;
        for table in FTS_TABLES {
            tx.execute(&format!("INSERT INTO {table}({table}) VALUES('optimize')"), [])
                .map_err(|e| error(format!("legacy {table} cleanup failed: {e}")))?;
        }
        tx.commit().map_err(error)?;
        let mode: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0)).map_err(error)?;
        if mode.eq_ignore_ascii_case("wal") {
            let (busy, log, checkpointed): (i64, i64, i64) = conn.query_row(
                "PRAGMA wal_checkpoint(TRUNCATE)", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            ).map_err(error)?;
            if busy != 0 || log != 0 || checkpointed != 0 {
                return Err(error("legacy FTS cleanup WAL checkpoint did not complete"));
            }
        }
        conn.execute("INSERT INTO memory_fts_erasure_state VALUES (1, 1)
                      ON CONFLICT(singleton) DO UPDATE SET version = excluded.version", [])
            .map_err(error)?;
        Ok(())
    })
}
