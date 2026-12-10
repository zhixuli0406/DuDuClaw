//! Company Drive watches. Callers enforce RPC authorization; malformed state
//! is never replaced by an empty store. No bearer credentials belong here.
use std::collections::{BTreeMap, BTreeSet};
use rusqlite::{Connection, params};
use crate::fs_safe::sqlite::Connection as PrivateConnection;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const MAX_WATCHES: usize = 20;
pub(crate) const LEGACY_RECREATE: &str = "監看格式已更新，請重新建立以確認資料夾成員與共用雲端硬碟";
pub const MAX_NEW_FILES: usize = 10_000;
const MAX_STORE_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchState { Active, Paused }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind { Created, Modified, Removed }

impl ChangeKind {
    pub fn as_str(self) -> &'static str {
        match self { Self::Created => "created", Self::Modified => "modified", Self::Removed => "removed" }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub name: String,
    pub mime_type: String,
    pub modified_time: String,
}

impl Member {
    pub(super) fn from_file(file: &super::DriveFile) -> Result<Self, super::DriveError> {
        let member = Self { name: super::clean_name(&file.name), mime_type: file.mime_type.clone(),
            modified_time: file.modified_time.clone() };
        if !valid_id(&file.id) || !member.valid() { return Err(super::DriveError::InvalidResponse); }
        Ok(member)
    }

    fn valid(&self) -> bool {
        self.name.chars().count() <= 200 && !self.name.chars().any(char::is_control)
            && bounded_text(&self.mime_type, 256) && self.mime_type.is_ascii()
            && chrono::DateTime::parse_from_rfc3339(&self.modified_time).is_ok()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriveWatch {
    pub id: String,
    pub folder_id: String,
    #[serde(default)]
    pub folder_name: String,
    #[serde(default)]
    pub drive_id: Option<String>,
    #[serde(default)]
    pub members: BTreeMap<String, Member>,
    /// Initial change-log catch-up spans baseline enumeration and all replay
    /// pages, including retries/restarts. Unknown tombstones are conservative
    /// removals until the first terminal changes page commits.
    #[serde(default = "baseline_pending")]
    pub baseline_replay_pending: bool,
    pub recursive: bool,
    pub kinds: Vec<ChangeKind>,
    pub mime_prefixes: Vec<String>,
    pub created_by: String,
    /// Company backend and Drive permission id, never an OAuth token.
    pub connection_id: String,
    pub created_at: String,
    pub start_page_token: String,
    pub cursor: String,
    pub state: WatchState,
    pub last_ok: Option<String>,
    pub last_error: Option<String>,
    #[serde(default)]
    pub failures: u32,
    #[serde(default)]
    pub backoff_secs: u64,
    #[serde(default)]
    pub next_poll_at: i64,
    /// Only files created since this watch began. Old files do not consume
    /// this set. It distinguishes a new file from its later modifications.
    #[serde(default)]
    pub observed_new_files: BTreeSet<String>,
}

fn baseline_pending() -> bool { true }

impl DriveWatch {
    pub fn new(folder_id: String, created_by: String, connection_id: String,
        start_page_token: String, created_at: String) -> Self {
        Self {
            id: format!("dw_{}", uuid::Uuid::new_v4().simple()), folder_id,
            recursive: false, folder_name: String::new(), drive_id: None, members: BTreeMap::new(), baseline_replay_pending: true,
            kinds: vec![ChangeKind::Created, ChangeKind::Modified, ChangeKind::Removed],
            mime_prefixes: Vec::new(), created_by, connection_id, created_at,
            cursor: start_page_token.clone(), start_page_token, state: WatchState::Active,
            last_ok: None, last_error: None, failures: 0, backoff_secs: 0,
            next_poll_at: 0, observed_new_files: BTreeSet::new(),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if !valid_id(&self.id) || !valid_id(&self.folder_id) || self.recursive
            || self.folder_name.chars().count() > 200 || self.folder_name.chars().any(char::is_control)
            || !bounded_text(&self.created_by, 256) || !bounded_text(&self.connection_id, 512)
            || !valid_cursor(&self.start_page_token) || !valid_cursor(&self.cursor)
            || chrono::DateTime::parse_from_rfc3339(&self.created_at).is_err()
            || self.kinds.is_empty() || self.kinds.len() > 3
            || self.mime_prefixes.len() > 32
            || self.mime_prefixes.iter().any(|s| !bounded_text(s, 128) || !s.is_ascii())
            || self.drive_id.as_ref().is_some_and(|id| !valid_id(id))
            || self.members.len() > MAX_NEW_FILES
            || self.members.iter().any(|(id, member)| !valid_id(id) || !member.valid())
            || self.observed_new_files.len() > MAX_NEW_FILES
            || self.observed_new_files.iter().any(|id| !valid_id(id))
        {
            return Err("invalid Drive watch".into());
        }
        Ok(())
    }
}

pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 256
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn bounded_text(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && !s.chars().any(char::is_control)
}

pub(super) fn valid_cursor(s: &str) -> bool { bounded_text(s, 4096) }

pub fn store_path(home: &Path) -> PathBuf { crate::fs_safe::sqlite::database_path(home, "drive-watches.db") }

#[derive(Serialize, Deserialize)]
struct Store { version: u32, watches: Vec<DriveWatch> }

fn load_legacy(home: &Path) -> Result<Vec<DriveWatch>, String> {
    use std::io::Read;
    let file = match std::fs::File::open(home.join("drive_watch/watches.json")) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err("cannot read Drive watches".into()),
    };
    let mut raw = Vec::new();
    file.take(MAX_STORE_BYTES + 1).read_to_end(&mut raw).map_err(|_| "cannot read Drive watches")?;
    if raw.len() as u64 > MAX_STORE_BYTES { return Err("Drive watch store too large".into()); }
    let store: Store = serde_json::from_slice(&raw).map_err(|_| "invalid Drive watch store")?;
    if store.version != 1 || store.watches.len() > MAX_WATCHES { return Err("invalid Drive watch store".into()); }
    let mut ids = BTreeSet::new();
    for watch in &store.watches {
        watch.validate()?;
        if !ids.insert(&watch.id) { return Err("duplicate Drive watch id".into()); }
    }
    Ok(store.watches)
}

// The signed document, receipts and event rows share one SQLite transaction.
// This replaces the JSON commit split; the old file is read once for migration.
fn connection(home: &Path) -> Result<PrivateConnection, String> {
    duduclaw_mcp_boundary::io_authority::verify_before_io().map_err(|_| "Drive store access denied")?;
    let mut conn = crate::fs_safe::sqlite::open(home, "drive-watches.db")?;
    conn.execute_batch("PRAGMA journal_mode=WAL;
        PRAGMA busy_timeout=5000;
        PRAGMA synchronous=FULL;
        CREATE TABLE IF NOT EXISTS drive_watch_outbox (
            id INTEGER PRIMARY KEY AUTOINCREMENT, event TEXT NOT NULL,
            payload TEXT NOT NULL, ts TEXT NOT NULL, source TEXT);
        CREATE TABLE IF NOT EXISTS drive_watch_state (
            id INTEGER PRIMARY KEY CHECK (id=1), body TEXT NOT NULL, mac TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS drive_watch_page_events (
            watch_id TEXT NOT NULL, page_key TEXT NOT NULL, event_key TEXT NOT NULL,
            PRIMARY KEY(watch_id,page_key,event_key));")
        .map_err(|_| "cannot initialize Drive watch store")?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|_| "cannot initialize Drive watch transaction")?;
    let exists: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM drive_watch_state)", [], |r| r.get(0))
        .map_err(|_| "cannot read Drive watch store")?;
    if !exists {
        let mut watches = load_legacy(home)?;
        // Old cursors have neither a membership baseline nor a pinned driveId.
        // Do not silently claim removal coverage after upgrading this draft.
        for watch in &mut watches {
            watch.state = WatchState::Paused;
            watch.last_error = Some(LEGACY_RECREATE.into());
        }
        save(&tx, home, &watches)?;
    }
    tx.commit().map_err(|_| "cannot initialize Drive watch store")?;
    Ok(conn)
}

fn read(conn: &Connection, home: &Path) -> Result<Vec<DriveWatch>, String> {
    let (raw, tag): (String, String) = conn.query_row(
        "SELECT body,mac FROM drive_watch_state WHERE id=1", [], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(|_| "cannot read Drive watch store")?;
    if raw.len() as u64 > MAX_STORE_BYTES || !super::auth::verify(home, b"state", &[raw.as_bytes()], &tag) {
        return Err("invalid Drive watch signature".into());
    }
    let store: Store = serde_json::from_str(&raw).map_err(|_| "invalid Drive watch store")?;
    if store.version != 2 || store.watches.len() > MAX_WATCHES { return Err("invalid Drive watch store".into()); }
    let mut ids = BTreeSet::new();
    for watch in &store.watches {
        watch.validate()?;
        if !ids.insert(&watch.id) { return Err("duplicate Drive watch id".into()); }
    }
    Ok(store.watches)
}

fn save(conn: &Connection, home: &Path, watches: &[DriveWatch]) -> Result<(), String> {
    for watch in watches { watch.validate()?; }
    let raw = serde_json::to_string(&Store { version: 2, watches: watches.to_vec() })
        .map_err(|_| "cannot encode Drive watches")?;
    if raw.len() as u64 > MAX_STORE_BYTES { return Err("Drive watch store too large".into()); }
    let tag = super::auth::sign(home, b"state", &[raw.as_bytes()])?;
    conn.execute("INSERT OR REPLACE INTO drive_watch_state(id,body,mac) VALUES(1,?1,?2)", params![raw, tag])
        .map_err(|_| "cannot save Drive watches")?;
    Ok(())
}

pub fn load_all(home: &Path) -> Result<Vec<DriveWatch>, String> {
    let conn = connection(home)?;
    read(&conn, home)
}

pub fn get(home: &Path, id: &str) -> Result<Option<DriveWatch>, String> {
    Ok(load_all(home)?.into_iter().find(|w| w.id == id))
}

fn modify<T>(home: &Path, f: impl FnOnce(&mut Vec<DriveWatch>, &rusqlite::Transaction<'_>) -> Result<T, String>) -> Result<T, String> {
    let mut conn = connection(home)?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|_| "cannot begin Drive watch transaction")?;
    let mut watches = read(&tx, home)?;
    let value = f(&mut watches, &tx)?;
    save(&tx, home, &watches)?;
    duduclaw_mcp_boundary::io_authority::verify_before_io().map_err(|_| "Drive store access denied")?;
    tx.commit().map_err(|_| "cannot commit Drive watches")?;
    Ok(value)
}

pub(crate) fn insert(home: &Path, watch: DriveWatch) -> Result<(), String> {
    watch.validate()?;
    modify(home, |watches, _| {
        if watches.len() >= MAX_WATCHES || watches.iter().any(|w| w.id == watch.id) {
            return Err("Drive watch limit or duplicate id".into());
        }
        watches.push(watch);
        Ok(())
    })
}

/// Removal and receipt cleanup commit together, under the per-watch poll lock.
pub(crate) fn remove(home: &Path, id: &str) -> Result<Option<DriveWatch>, String> {
    let _guard = try_watch_lock(home, id)?.ok_or("Drive watch is busy")?;
    modify(home, |watches, tx| {
        tx.execute("DELETE FROM drive_watch_page_events WHERE watch_id=?1", [id])
            .map_err(|_| "cannot remove Drive receipts")?;
        tx.execute("DELETE FROM drive_watch_outbox WHERE json_extract(payload,'$.watch_id')=?1", [id])
            .map_err(|_| "cannot remove pending Drive events")?;
        Ok(watches.iter().position(|w| w.id == id).map(|i| watches.remove(i)))
    })
}

/// Resume keeps the cursor and membership baseline, serialized against polling.
pub(crate) fn resume(home: &Path, previous: &DriveWatch) -> Result<DriveWatch, String> {
    if previous.last_error.as_deref() == Some(LEGACY_RECREATE) {
        return Err("drive_watch.recreate".into());
    }
    let _guard = try_watch_lock(home, &previous.id)?.ok_or("Drive watch is busy")?;
    let mut next = previous.clone();
    next.state = WatchState::Active;
    next.last_error = None;
    next.failures = 0;
    next.backoff_secs = 0;
    next.next_poll_at = 0;
    replace(home, previous, next.clone())?;
    Ok(next)
}

pub(super) fn sweep_orphans(home: &Path) -> Result<(), String> {
    let mut conn = connection(home)?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|_| "cannot begin Drive receipt sweep")?;
    let watches = read(&tx, home)?;
    let ids = {
        let mut stmt = tx.prepare("SELECT DISTINCT watch_id FROM drive_watch_page_events")
            .map_err(|_| "cannot read Drive receipts")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))
            .map_err(|_| "cannot read Drive receipts")?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|_| "cannot read Drive receipts")?
    };
    for id in ids {
        if !watches.iter().any(|w| w.id == id) {
            tx.execute("DELETE FROM drive_watch_page_events WHERE watch_id=?1", [id])
                .map_err(|_| "cannot sweep Drive receipts")?;
        }
    }
    tx.commit().map_err(|_| "cannot commit Drive receipt sweep")?;
    crate::events_store::EventBusStore::retire_legacy_drive_receipts(home)
}

fn replace_in(watches: &mut [DriveWatch], previous: &DriveWatch, next: DriveWatch) -> Result<(), String> {
    let current = watches.iter_mut().find(|w| w.id == previous.id).ok_or("Drive watch removed")?;
    if current != previous { return Err("Drive watch changed".into()); }
    *current = next;
    Ok(())
}

pub(super) fn replace(home: &Path, previous: &DriveWatch, next: DriveWatch) -> Result<(), String> {
    modify(home, |watches, _| replace_in(watches, previous, next))
}

pub(super) fn commit_page(home: &Path, previous: &DriveWatch, next: DriveWatch, payloads: &[String]) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    let page_key = format!("{:x}", Sha256::digest(previous.cursor.as_bytes()));
    modify(home, |watches, tx| {
        // CAS first, but the updated membership/cursor becomes visible only
        // when every authenticated event and receipt below is durable.
        replace_in(watches, previous, next)?;
        tx.execute("DELETE FROM drive_watch_page_events WHERE watch_id=?1 AND page_key<>?2",
            params![previous.id, page_key]).map_err(|_| "cannot retire Drive receipts")?;
        let pending: usize = tx.query_row("SELECT COUNT(*) FROM drive_watch_outbox", [], |r| r.get(0))
            .map_err(|_| "cannot count Drive events")?;
        if pending.saturating_add(payloads.len()) > MAX_NEW_FILES { return Err("Drive outbox full".into()); }
        let ts = chrono::Utc::now().to_rfc3339();
        for payload in payloads {
            let event_key = format!("{:x}", Sha256::digest(payload.as_bytes()));
            let inserted = tx.execute("INSERT OR IGNORE INTO drive_watch_page_events(watch_id,page_key,event_key) VALUES(?1,?2,?3)",
                params![previous.id, page_key, event_key]).map_err(|_| "cannot save Drive receipt")?;
            if inserted != 0 {
                tx.execute("INSERT INTO drive_watch_outbox(event,payload,ts) VALUES('drive_file',?1,?2)", params![payload, ts])
                    .map_err(|_| "cannot append Drive event")?;
                let id = tx.last_insert_rowid();
                let tag = super::auth::sign(home, b"event", &[&id.to_be_bytes(), b"drive_file", payload.as_bytes(), ts.as_bytes()])?;
                tx.execute("UPDATE drive_watch_outbox SET source=?1 WHERE id=?2", params![tag, id])
                    .map_err(|_| "cannot authenticate Drive event")?;
            }
        }
        Ok(())
    })
}

/// Only this gateway-private outbox is eligible for authenticated delivery.
/// Public events.db rows never enter this reader, even if they copy a MAC.
pub(crate) fn pending_events(home: &Path, limit: i64) -> Result<Vec<crate::events_store::EventRow>, String> {
    if !store_path(home).exists() && !home.join("drive_watch/watches.json").exists() { return Ok(Vec::new()); }
    let conn = connection(home)?;
    let mut stmt = conn.prepare("SELECT id,event,payload,ts,source FROM drive_watch_outbox ORDER BY id LIMIT ?1")
        .map_err(|_| "cannot read Drive outbox")?;
    let rows = stmt.query_map([limit.clamp(1, 1000)], |r| Ok(crate::events_store::EventRow {
        id: r.get(0)?, event: r.get(1)?, payload: r.get(2)?, ts: r.get(3)?, source: r.get(4)?,
    })).map_err(|_| "cannot read Drive outbox")?;
    rows.collect::<Result<Vec<_>, _>>().map_err(|_| "cannot read Drive outbox".into())
}

pub(crate) fn acknowledge_event(home: &Path, id: i64) -> Result<(), String> {
    let conn = connection(home)?;
    conn.execute("DELETE FROM drive_watch_outbox WHERE id=?1", [id])
        .map_err(|_| "cannot acknowledge Drive event")?;
    Ok(())
}

pub(crate) fn try_watch_lock(home: &Path, id: &str) -> Result<Option<duduclaw_core::fs_lock::FileLockGuard>, String> {
    if !valid_id(id) { return Err("invalid Drive watch id".into()); }
    let dir = home.join("drive_watch/locks");
    std::fs::create_dir_all(&dir).map_err(|_| "cannot create Drive watch lock")?;
    match duduclaw_core::fs_lock::lock_exclusive_within(&dir.join(id), std::time::Duration::ZERO) {
        Ok(lock) => Ok(Some(lock)),
        Err(e) if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) => Ok(None),
        Err(_) => Err("cannot lock Drive watch".into()),
    }
}
