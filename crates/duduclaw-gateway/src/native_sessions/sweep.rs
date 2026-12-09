//! Native history deletion and retention. Requests survive failures and may be
//! queued by an offline CLI; only the gateway-lock holder touches archives.
//! The queue and generation index contain digests, never conversation text or
//! raw session ids. A revision fences turns admitted before a deletion.
use std::collections::HashSet;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use chrono::{DateTime, Utc};
use rusqlite::params;
use sha2::{Digest, Sha256};

use super::{config::NativeSessionsConfig, store::NativeSessionStore};
use crate::fs_safe::{EntryKind, SafeDir};

pub(super) fn serial() -> Result<MutexGuard<'static, ()>, String> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().map_err(|_| "native cleanup lock unavailable".into())
}

fn db_error(_: rusqlite::Error) -> String { "native cleanup database operation failed".into() }
fn fs_error(_: std::io::Error) -> String { "native cleanup filesystem operation failed".into() }

pub(super) fn session_tag(session: &str) -> String {
    hex::encode(Sha256::digest(session.as_bytes()))
}

// Separate from threads.db: the CLI can enqueue a revocation without opening
// the gateway-owned archive store or acquiring its process-lifetime lock.
pub(super) fn request_db(home: &Path) -> Result<crate::fs_safe::sqlite::Connection, String> {
    let db = crate::fs_safe::sqlite::open(home, "native_cleanup.db")?;
    db.busy_timeout(std::time::Duration::from_secs(5)).map_err(db_error)?;
    db.execute_batch("PRAGMA synchronous=FULL; PRAGMA trusted_schema=OFF;
        CREATE TABLE IF NOT EXISTS native_cleanup_state(id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL);
        INSERT OR IGNORE INTO native_cleanup_state VALUES(1,0);
        CREATE TABLE IF NOT EXISTS native_cleanup_requests(
            scope TEXT NOT NULL, target TEXT NOT NULL, PRIMARY KEY(scope,target));").map_err(db_error)?;
    Ok(db)
}

pub(crate) fn revision(home: &Path) -> Result<i64, String> {
    request_db(home)?.query_row("SELECT revision FROM native_cleanup_state WHERE id=1", [], |r| r.get(0))
        .map_err(db_error)
}

pub(super) fn check_revision(db: &rusqlite::Connection, expected: i64) -> Result<(), String> {
    let valid: bool = db.query_row("SELECT revision=?1 AND NOT EXISTS(SELECT 1 FROM native_cleanup_requests)
        FROM native_cleanup_state WHERE id=1", [expected], |r| r.get(0)).map_err(db_error)?;
    if valid { Ok(()) } else { Err("native turn invalidated by cleanup".into()) }
}

fn enqueue(home: &Path, scope: &str, target: &str) -> Result<(), String> {
    let db = request_db(home)?;
    let tx = db.unchecked_transaction().map_err(db_error)?;
    tx.execute("UPDATE native_cleanup_state SET revision=revision+1 WHERE id=1", []).map_err(db_error)?;
    tx.execute("INSERT OR IGNORE INTO native_cleanup_requests(scope,target) VALUES(?1,?2)",
        params![scope, target]).map_err(db_error)?;
    tx.commit().map_err(db_error)
}

fn request(home: &Path, scope: &str, target: &str) -> Result<(), String> {
    let _serial = serial()?;
    enqueue(home, scope, target)?;
    if !duduclaw_core::gateway_instance::held(home) {
        tracing::warn!(count = 1, "Native cleanup queued for gateway lock holder");
        return Ok(());
    }
    let store = NativeSessionStore::open(home)?;
    let result = drain(home, &store);
    cleanup_plaintext(home);
    result.map(|_| ())
}

pub(crate) fn remove_session(home: &Path, session: &str) -> Result<(), String> {
    request(home, "session", &session_tag(session))
}

pub(crate) fn session_deleted(home: &Path, session: &str) {
    if remove_session(home, session).is_err() {
        tracing::warn!(count = 1, "Native session deletion deferred to sweep");
    }
}

pub(crate) fn remove_agent(home: &Path, agent: &str) -> Result<(), String> {
    if !duduclaw_core::is_valid_agent_id(agent) { return Err("invalid native agent identity".into()); }
    request(home, "agent", agent)
}

pub(crate) fn wipe_all(home: &Path) -> Result<(), String> { request(home, "all", "") }

/// Called after the effective artifact has been committed, including raw and
/// whole-table writers. The periodic job also catches out-of-process edits.
pub(crate) fn config_committed(path: &Path) {
    let result = match path.file_name().and_then(|s| s.to_str()) {
        Some("agent.toml") => (|| {
            let dir = path.parent().ok_or("missing native agent directory")?;
            let home = dir.parent().and_then(Path::parent).ok_or("missing native home")?;
            let agent = dir.file_name().and_then(|v| v.to_str()).ok_or("invalid native agent")?;
            if !agent_enabled(home, agent) { remove_agent(home, agent)?; }
            Ok::<(), String>(())
        })(),
        Some("config.toml") => match path.parent() {
            Some(home) if !NativeSessionsConfig::load(home).enabled => wipe_all(home),
            _ => Ok(()),
        },
        _ => Ok(()),
    };
    if result.is_err() { tracing::warn!(count = 1, "Native settings cleanup deferred to sweep"); }
}

fn agent_enabled(home: &Path, agent: &str) -> bool {
    if !duduclaw_core::is_valid_agent_id(agent) { return false; }
    let dir = home.join("agents").join(agent);
    let Ok(text) = duduclaw_core::agent_toml::read_effective_text(&dir) else { return false; };
    let Ok(table) = text.parse::<toml::Table>() else { return false; };
    let runtime = table.get("runtime");
    runtime.and_then(|r| r.get("native_resume")).and_then(toml::Value::as_bool) == Some(true)
        && matches!(runtime.and_then(|r| r.get("provider")).and_then(toml::Value::as_str), Some("codex" | "grok"))
        && table.get("agent").and_then(|a| a.get("status")).and_then(toml::Value::as_str) != Some("deleted")
}

fn native_root(home: &Path) -> Result<SafeDir, String> {
    let home = SafeDir::open_nofollow(home, false).map_err(fs_error)?;
    let run = home.child_dir("run", false).map_err(fs_error)?.ok_or("missing native run directory")?;
    run.child_dir("native", false).map_err(fs_error)?.ok_or_else(|| "missing native store".into())
}

fn delete_agent_files(home: &Path, agent: &str) -> Result<(), String> {
    let root = native_root(home)?;
    for runtime in ["codex", "grok"] {
        if let Some(dir) = root.child_dir(runtime, false).map_err(fs_error)? {
            crate::runtime::grok::session_files::remove_tree(&dir, agent, 0)?;
        }
    }
    Ok(())
}

fn delete_scope(home: &Path, store: &NativeSessionStore, scope: &str, target: &str) -> Result<usize, String> {
    store.check()?;
    match scope {
        "session" => {
            let mut stmt = store.db.prepare("SELECT runtime,agent_id,session_key FROM native_thread_sessions WHERE session_tag=?1")
                .map_err(db_error)?;
            let keys = stmt.query_map([target], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))
                .map_err(db_error)?.collect::<Result<Vec<_>, _>>().map_err(db_error)?;
            for (runtime, agent, key) in &keys {
                store.remove_key_unlocked(runtime, agent, key)?;
            }
            store.db.execute("DELETE FROM native_thread_sessions WHERE session_tag=?1", [target]).map_err(db_error)?;
            Ok(keys.len())
        }
        "agent" => {
            if !duduclaw_core::is_valid_agent_id(target) { return Err("invalid native cleanup agent".into()); }
            let count = store.db.execute("DELETE FROM native_threads WHERE agent_id=?1", [target]).map_err(db_error)?;
            delete_agent_files(home, target)?;
            store.db.execute("DELETE FROM native_thread_sessions WHERE agent_id=?1", [target]).map_err(db_error)?;
            Ok(count)
        }
        "all" if target.is_empty() => {
            let count = store.db.execute("DELETE FROM native_threads", []).map_err(db_error)?;
            let root = native_root(home)?;
            for runtime in ["codex", "grok"] {
                crate::runtime::grok::session_files::remove_tree(&root, runtime, 0)?;
            }
            store.db.execute("DELETE FROM native_thread_sessions", []).map_err(db_error)?;
            Ok(count)
        }
        _ => Err("invalid native cleanup scope".into()),
    }
}

fn drain(home: &Path, store: &NativeSessionStore) -> Result<usize, String> {
    let db = request_db(home)?;
    let tx = db.unchecked_transaction().map_err(db_error)?;
    tx.execute("UPDATE native_cleanup_state SET revision=revision WHERE id=1", []).map_err(db_error)?;
    let mut stmt = tx.prepare("SELECT scope,target FROM native_cleanup_requests").map_err(db_error)?;
    let requests = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(db_error)?.collect::<Result<Vec<_>, _>>().map_err(db_error)?;
    let mut removed = 0;
    let mut failed = 0;
    for (scope, target) in requests {
        match delete_scope(home, store, &scope, &target) {
            Ok(count) => {
                removed += count;
                tx.execute("DELETE FROM native_cleanup_requests WHERE scope=?1 AND target=?2", params![scope, target]).map_err(db_error)?;
            }
            Err(_) => failed += 1,
        }
    }
    drop(stmt);
    tx.commit().map_err(db_error)?;
    if removed > 0 { tracing::info!(count = removed, "Removed native session archives"); }
    if failed > 0 {
        tracing::warn!(count = failed, "Native cleanup requests retained for retry");
        return Err("native cleanup incomplete".into());
    }
    Ok(removed)
}

fn cleanup_plaintext(home: &Path) -> usize {
    // P6 puts both runtimes in owned call homes. The existing no-follow sweep
    // checks each call's flock; live calls clean up through their drop guards.
    let owned = crate::runtime::codex::owned_home::run_parent(home);
    // Pin/check the full ancestor chain before calling the existing call-lock
    // aware sweeper (which also opens the final directory with O_NOFOLLOW).
    let mut removed = match SafeDir::open_nofollow(&owned, false) {
        Ok(_parent) => crate::runtime::codex::owned_home::sweep_older_than(&owned, std::time::Duration::ZERO),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
        Err(_) => {
            tracing::warn!(count = 1, "Native plaintext sweep refused an unsafe directory");
            0
        }
    };
    // Pre-P6 ledgered Grok sessions may still live in the host home. Never
    // enumerate unledgered UUIDs or guess a cwd for a relative GROK_HOME.
    let user_home = crate::runtime::grok::resolve_user_home(home, std::env::var("HOME").ok().as_deref());
    let root = std::env::var_os("GROK_HOME").filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from).unwrap_or_else(|| user_home.join(".grok"));
    if root.is_absolute() {
        match crate::runtime::grok::session_files::sweep(home, &root) {
            Ok(count) => removed += count,
            Err(_) => tracing::warn!(count = 1, "Ledgered Grok plaintext cleanup deferred"),
        }
    }
    if removed > 0 { tracing::info!(count = removed, "Removed idle native plaintext call directories"); }
    removed
}

/// Startup and hourly entry. No queue, DB or filesystem mutation without the
/// gateway lock. Configuration is loaded anew on every pass.
pub(crate) fn run(home: &Path) -> Result<usize, String> {
    if !duduclaw_core::gateway_instance::held(home) { return Err("native sweep requires gateway lock".into()); }
    let _serial = serial()?;
    let result = run_locked(home);
    let plaintext = cleanup_plaintext(home);
    result.map(|removed| removed + plaintext)
}

fn run_locked(home: &Path) -> Result<usize, String> {
    let store = NativeSessionStore::open(home)?;
    let mut removed = drain(home, &store)?;
    let config = NativeSessionsConfig::load(home);
    if !config.enabled {
        enqueue(home, "all", "")?;
        removed += drain(home, &store)?;
    } else {
        let mut stmt = store.db.prepare("SELECT runtime,agent_id,session_key,gateway_epoch,last_used_at FROM native_threads")
            .map_err(db_error)?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?,
            r.get::<_, String>(2)?, r.get::<_, Vec<u8>>(3)?, r.get::<_, String>(4)?)))
            .map_err(db_error)?.collect::<Result<Vec<_>, _>>().map_err(db_error)?;
        let live = live_session_keys(home, &store)?;
        let cutoff = Utc::now() - chrono::Duration::days(i64::from(config.idle_days));
        let mut keep = HashSet::new();
        let mut invalidated = false;
        for (runtime, agent, key, epoch, last_used) in rows {
            let indexed: bool = store.db.query_row("SELECT EXISTS(SELECT 1 FROM native_thread_sessions
                WHERE runtime=?1 AND agent_id=?2 AND session_key=?3)", params![runtime, agent, key], |r| r.get(0)).map_err(db_error)?;
            let expired = DateTime::parse_from_rfc3339(&last_used).map_or(true, |t| t.with_timezone(&Utc) < cutoff);
            if !live.contains(&key) || expired || epoch.as_slice() != store.gateway_epoch().as_slice() || !indexed || !agent_enabled(home, &agent) {
                if !invalidated {
                    request_db(home)?.execute("UPDATE native_cleanup_state SET revision=revision+1 WHERE id=1", []).map_err(db_error)?;
                    invalidated = true;
                }
                store.remove_key_unlocked(&runtime, &agent, &key)?;
                removed += 1;
            } else { keep.insert((runtime, agent, format!("{key}.seal"))); }
        }
        // Includes crash leftovers (.tmp), old-epoch files, and plaintext
        // accidentally left under the archive tree. Refuse links at every level.
        let root = native_root(home)?;
        for runtime in ["codex", "grok"] {
            let Some(dir) = root.child_dir(runtime, false).map_err(fs_error)? else { continue; };
            for entry in dir.list().map_err(fs_error)? {
                if entry.kind != EntryKind::Dir { return Err("invalid native agent directory".into()); }
                if !agent_enabled(home, &entry.name) {
                    crate::runtime::grok::session_files::remove_tree(&dir, &entry.name, 0)?;
                    continue;
                }
                let agent = dir.child_dir(&entry.name, false).map_err(fs_error)?.ok_or("native agent disappeared")?;
                for file in agent.list().map_err(fs_error)? {
                    if keep.contains(&(runtime.to_owned(), entry.name.clone(), file.name.clone())) { continue; }
                    match file.kind {
                        EntryKind::File => agent.remove_file(&file.name).map_err(fs_error)?,
                        EntryKind::Dir => crate::runtime::grok::session_files::remove_tree(&agent, &file.name, 0)?,
                        EntryKind::Other => return Err("native cleanup refuses links or special files".into()),
                    }
                    removed += 1;
                }
            }
        }
        store.db.execute("DELETE FROM native_thread_sessions WHERE NOT EXISTS(SELECT 1 FROM native_threads t
            WHERE t.runtime=native_thread_sessions.runtime AND t.agent_id=native_thread_sessions.agent_id
            AND t.session_key=native_thread_sessions.session_key)", []).map_err(db_error)?;
    }
    if removed > 0 { tracing::info!(count = removed, "Native retention sweep completed"); }
    Ok(removed)
}


fn live_session_keys(home: &Path, store: &NativeSessionStore) -> Result<HashSet<String>, String> {
    let root = SafeDir::open_nofollow(home, false).map_err(fs_error)?;
    if root.entry("sessions.db").map_err(fs_error)?.is_none() { return Ok(HashSet::new()); }
    let db = crate::fs_safe::sqlite::open_existing(home, "sessions.db", crate::fs_safe::sqlite::Access::ReadOnly)?;
    let mut stmt = db.prepare("SELECT id,created_at FROM sessions").map_err(db_error)?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).map_err(db_error)?;
    let mut keys = HashSet::new();
    for row in rows {
        let (session, generation) = row.map_err(db_error)?;
        keys.insert(store.session_key(&session, &generation)?);
    }
    Ok(keys)
}

pub(crate) fn spawn(home: std::path::PathBuf) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(3600));
        loop {
            interval.tick().await;
            let home = home.clone();
            let result = tokio::task::spawn_blocking(move || run(&home)).await;
            if !matches!(result, Ok(Ok(_))) {
                tracing::warn!(count = 1, "Native retention sweep incomplete");
            }
        }
    });
}

#[cfg(test)]
#[path = "sweep_tests.rs"]
pub(crate) mod tests;
