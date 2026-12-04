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

/// Upgrade the existing singleton under the same lock used to claim legacy work.
pub(crate) fn initialize_state(conn: &Connection) -> Result<()> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate).map_err(error)?;
    tx.execute_batch("CREATE TABLE IF NOT EXISTS memory_fts_erasure_state (
        singleton INTEGER PRIMARY KEY CHECK(singleton = 1), version INTEGER NOT NULL
    )").map_err(error)?;
    let columns = {
        let mut stmt = tx.prepare("PRAGMA table_info(memory_fts_erasure_state)").map_err(error)?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(1)).map_err(error)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(error)?
    };
    for (name, definition) in [
        ("state", "TEXT NOT NULL DEFAULT 'pending'"),
        ("claimed_at", "INTEGER NOT NULL DEFAULT 0"),
        ("claim_id", "TEXT"),
        ("cleanup_token", "TEXT"),
    ] {
        if !columns.iter().any(|column| column == name) {
            tx.execute_batch(&format!("ALTER TABLE memory_fts_erasure_state ADD COLUMN {name} {definition}"))
                .map_err(error)?;
        }
    }
    tx.commit().map_err(error)
}

fn pending_token(conn: &Connection) -> Result<Option<String>> {
    use rusqlite::OptionalExtension;
    conn.query_row("SELECT cleanup_token FROM memory_fts_erasure_state WHERE singleton = 1",
        [], |r| r.get::<_, Option<String>>(0)).optional().map(|v| v.flatten()).map_err(error)
}

pub(crate) fn cleanup_pending(conn: &Connection) -> Result<bool> {
    Ok(pending_token(conn)?.is_some())
}

/// Written INSIDE the deletion transaction: a crash after commit must be retryable.
/// A fresh token prevents a finalizer from clearing a concurrent erasure's marker.
pub(crate) fn mark_pending(conn: &Connection) -> Result<()> {
    if conn.is_autocommit() { return Err(error("erasure marker requires a transaction")); }
    conn.execute("INSERT INTO memory_fts_erasure_state(singleton, version, cleanup_token)
                  VALUES(1, 0, ?1) ON CONFLICT(singleton) DO UPDATE SET cleanup_token = excluded.cleanup_token",
        [uuid::Uuid::new_v4().to_string()]).map_err(error)?;
    Ok(())
}

fn checkpoint(conn: &Connection) -> Result<()> {
    let mode: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0)).map_err(error)?;
    if mode.eq_ignore_ascii_case("wal") {
        let (busy, log, checkpointed): (i64, i64, i64) = conn.query_row(
            "PRAGMA wal_checkpoint(TRUNCATE)", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        ).map_err(error)?;
        if busy != 0 || log < 0 || log != checkpointed {
            return Err(error("WAL checkpoint/truncate did not complete"));
        }
    }
    Ok(())
}

/// Return true while physical cleanup is pending. Keep secure_delete ON until
/// cleanup succeeds; after a retry, ON may remain the connection's safer policy.
/// Checkpoint/marker-clear errors cannot undo the committed deletion.
pub(crate) fn finalize_erasure(conn: &Connection) -> Result<bool> {
    let finalized = (|| -> Result<bool> {
        let Some(token) = pending_token(conn)? else { return Ok(false); };
        conn.pragma_update(None, "secure_delete", "ON").map_err(error)?;
        checkpoint(conn)?;
        conn.execute("UPDATE memory_fts_erasure_state SET cleanup_token = NULL
                      WHERE singleton = 1 AND cleanup_token = ?1", [token]).map_err(error)?;
        cleanup_pending(conn)
    })();
    match finalized {
        Ok(pending) => Ok(pending),
        Err(e) => {
            tracing::warn!(error = %e, "memory erasure physical cleanup pending");
            Ok(true)
        }
    }
}

pub(crate) fn retry_pending(conn: &Connection) -> Result<bool> {
    if !cleanup_pending(conn)? { return Ok(false); }
    finalize_erasure(conn)
}

/// Claim under a write lock, release before optimize/checkpoint. Recent claims
/// do not delay another opener; crashed claimers can be replaced after 10 min.
pub(crate) fn cleanup_legacy(conn: &Connection) -> Result<()> {
    initialize_state(conn)?;
    retry_pending(conn)?;
    cleanup_legacy_with(conn, || Ok(()))
}

fn cleanup_legacy_with(conn: &Connection, after_claim: impl FnOnce() -> Result<()>) -> Result<()> {
    let claim = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now().timestamp();
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate).map_err(error)?;
    let skip: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM memory_fts_erasure_state WHERE singleton = 1
         AND (version = 1 OR (state = 'running' AND claimed_at > ?1)))",
        [now - 600], |r| r.get(0),
    ).map_err(error)?;
    if skip { return tx.commit().map_err(error); }
    tx.execute("INSERT INTO memory_fts_erasure_state(singleton, version, state, claimed_at, claim_id)
                VALUES(1, 0, 'running', ?1, ?2) ON CONFLICT(singleton) DO UPDATE SET
                state = 'running', claimed_at = excluded.claimed_at, claim_id = excluded.claim_id",
        rusqlite::params![now, claim]).map_err(error)?;
    tx.commit().map_err(error)?;
    let previous: i64 = conn.query_row("PRAGMA secure_delete", [], |r| r.get(0)).map_err(error)?;
    conn.pragma_update(None, "secure_delete", "ON").map_err(error)?;
    let result = (|| {
        after_claim()?;
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate).map_err(error)?;
        // A stale claimant must not optimize or finish another claimant's work.
        let owned: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM memory_fts_erasure_state WHERE singleton = 1 AND claim_id = ?1)",
            [&claim], |r| r.get(0),
        ).map_err(error)?;
        if !owned { return Err(error("legacy cleanup claim superseded")); }
        for table in FTS_TABLES {
            tx.execute(&format!("INSERT INTO {table}({table}) VALUES('optimize')"), [])
                .map_err(error)?;
        }
        mark_pending(&tx)?;
        tx.commit().map_err(error)?;
        if finalize_erasure(conn)? { return Err(error("legacy cleanup checkpoint pending")); }
        conn.execute("UPDATE memory_fts_erasure_state SET version = 1, state = 'completed', claim_id = NULL
                      WHERE singleton = 1 AND claim_id = ?1", [&claim]).map_err(error)?;
        Ok(())
    })();
    if result.is_err() {
        // Failed work is immediately retryable; process death leaves the timed claim.
        conn.execute("UPDATE memory_fts_erasure_state SET state = 'pending', claim_id = NULL
                      WHERE singleton = 1 AND claim_id = ?1", [&claim]).map_err(error)?;
    }
    if !cleanup_pending(conn)? { restore_secure_delete(conn, previous)?; }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_legacy_openers_optimize_once_and_stale_claim_recovers() {
        use std::sync::{Arc, Barrier, atomic::{AtomicUsize, Ordering}};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("legacy-claim.db");
        let _engine = crate::SqliteMemoryEngine::new(&path).unwrap();
        let first = Connection::open(&path).unwrap();
        first.execute("DELETE FROM memory_fts_erasure_state", []).unwrap();
        let barrier = Arc::new(Barrier::new(2));
        let optimizations = Arc::new(AtomicUsize::new(0));
        std::thread::scope(|scope| {
            let barrier2 = barrier.clone();
            let count2 = optimizations.clone();
            let path2 = path.clone();
            let second = scope.spawn(move || {
                let conn = Connection::open(path2).unwrap();
                barrier2.wait();
                cleanup_legacy_with(&conn, || {
                    count2.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }).unwrap();
                barrier2.wait();
            });
            cleanup_legacy_with(&first, || {
                optimizations.fetch_add(1, Ordering::SeqCst);
                barrier.wait(); // First claim committed; second opener races here.
                barrier.wait(); // Second opener must skip without waiting for optimize.
                Ok(())
            }).unwrap();
            second.join().unwrap();
        });
        assert_eq!(optimizations.load(Ordering::SeqCst), 1);
        assert_eq!(first.query_row("SELECT state FROM memory_fts_erasure_state", [], |r| r.get::<_, String>(0)).unwrap(), "completed");
        first.execute("UPDATE memory_fts_erasure_state SET version = 0, state = 'running',
                       claimed_at = ?1, claim_id = 'crashed'", [chrono::Utc::now().timestamp() - 601]).unwrap();
        cleanup_legacy_with(&first, || {
            optimizations.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }).unwrap();
        assert_eq!(optimizations.load(Ordering::SeqCst), 2);
        assert_eq!(first.query_row("SELECT version FROM memory_fts_erasure_state", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    }

    #[test]
    fn marker_migration_preserves_completed_legacy_cleanup() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE memory_fts_erasure_state (
            singleton INTEGER PRIMARY KEY CHECK(singleton = 1), version INTEGER NOT NULL);
            INSERT INTO memory_fts_erasure_state VALUES(1, 1);").unwrap();
        initialize_state(&conn).unwrap();
        cleanup_legacy_with(&conn, || panic!("completed cleanup must not optimize")).unwrap();
        assert!(!cleanup_pending(&conn).unwrap());
    }

    #[test]
    fn marker_clear_error_keeps_marker_and_secure_delete_on() {
        let conn = Connection::open_in_memory().unwrap();
        initialize_state(&conn).unwrap();
        conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        mark_pending(&conn).unwrap();
        conn.execute_batch("COMMIT; PRAGMA secure_delete = OFF;
            CREATE TRIGGER fail_marker_clear BEFORE UPDATE OF cleanup_token ON memory_fts_erasure_state
            WHEN new.cleanup_token IS NULL BEGIN SELECT RAISE(ABORT, 'simulated cleanup error'); END;").unwrap();
        assert!(finalize_erasure(&conn).unwrap());
        assert!(cleanup_pending(&conn).unwrap());
        assert_eq!(conn.query_row("PRAGMA secure_delete", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        conn.execute_batch("DROP TRIGGER fail_marker_clear").unwrap();
        assert!(!retry_pending(&conn).unwrap());
    }
}
