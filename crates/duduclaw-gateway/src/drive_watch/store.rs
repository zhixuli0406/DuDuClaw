//! Company Drive watches. Callers enforce RPC authorization; malformed state
//! is never replaced by an empty store. No bearer credentials belong here.
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const MAX_WATCHES: usize = 20;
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
pub struct DriveWatch {
    pub id: String,
    pub folder_id: String,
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

impl DriveWatch {
    pub fn new(folder_id: String, created_by: String, connection_id: String,
        start_page_token: String, created_at: String) -> Self {
        Self {
            id: format!("dw_{}", uuid::Uuid::new_v4().simple()), folder_id,
            recursive: false,
            kinds: vec![ChangeKind::Created, ChangeKind::Modified, ChangeKind::Removed],
            mime_prefixes: Vec::new(), created_by, connection_id, created_at,
            cursor: start_page_token.clone(), start_page_token, state: WatchState::Active,
            last_ok: None, last_error: None, failures: 0, backoff_secs: 0,
            next_poll_at: 0, observed_new_files: BTreeSet::new(),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if !valid_id(&self.id) || !valid_id(&self.folder_id) || self.recursive
            || !bounded_text(&self.created_by, 256) || !bounded_text(&self.connection_id, 512)
            || !valid_cursor(&self.start_page_token) || !valid_cursor(&self.cursor)
            || chrono::DateTime::parse_from_rfc3339(&self.created_at).is_err()
            || self.kinds.is_empty() || self.kinds.len() > 3
            || self.mime_prefixes.len() > 32
            || self.mime_prefixes.iter().any(|s| !bounded_text(s, 128) || !s.is_ascii())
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

pub fn store_path(home: &Path) -> PathBuf { home.join("drive_watch/watches.json") }

#[derive(Serialize, Deserialize)]
struct Store { version: u32, watches: Vec<DriveWatch> }

pub fn load_all(home: &Path) -> Result<Vec<DriveWatch>, String> {
    use std::io::Read;
    let file = match std::fs::File::open(store_path(home)) {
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

pub fn get(home: &Path, id: &str) -> Result<Option<DriveWatch>, String> {
    Ok(load_all(home)?.into_iter().find(|w| w.id == id))
}

fn modify<T>(home: &Path, f: impl FnOnce(&mut Vec<DriveWatch>) -> Result<T, String>) -> Result<T, String> {
    let path = store_path(home);
    std::fs::create_dir_all(home.join("drive_watch")).map_err(|_| "cannot create Drive watch store")?;
    duduclaw_core::with_file_lock(&path, || {
        let mut watches = load_all(home).map_err(std::io::Error::other)?;
        let value = f(&mut watches).map_err(std::io::Error::other)?;
        for watch in &watches { watch.validate().map_err(std::io::Error::other)?; }
        let raw = serde_json::to_vec_pretty(&Store { version: 1, watches })?;
        duduclaw_agent::mcp_template::write_mcp_config_atomic(&path, &raw).map_err(std::io::Error::other)?;
        #[cfg(unix)]
        std::fs::File::open(home.join("drive_watch"))?.sync_all()?;
        Ok(value)
    }).map_err(|_| "cannot update Drive watches".into())
}

pub fn insert(home: &Path, watch: DriveWatch) -> Result<(), String> {
    watch.validate()?;
    modify(home, |watches| {
        if watches.len() >= MAX_WATCHES || watches.iter().any(|w| w.id == watch.id) {
            return Err("Drive watch limit or duplicate id".into());
        }
        watches.push(watch);
        Ok(())
    })
}

/// Removal shares the per-watch poll lock, so no event can be written after
/// a successful remove. A busy watch is retried by the administrative caller.
pub fn remove(home: &Path, id: &str) -> Result<Option<DriveWatch>, String> {
    let _guard = try_watch_lock(home, id)?.ok_or("Drive watch is busy")?;
    modify(home, |watches| Ok(watches.iter().position(|w| w.id == id).map(|i| watches.remove(i))))
}

/// Compare-and-swap prevents a stale page from replacing a changed record.
pub(super) fn replace(home: &Path, previous: &DriveWatch, next: DriveWatch) -> Result<(), String> {
    modify(home, |watches| {
        let current = watches.iter_mut().find(|w| w.id == previous.id).ok_or("Drive watch removed")?;
        if current != previous { return Err("Drive watch changed".into()); }
        *current = next;
        Ok(())
    })
}

pub(super) fn try_watch_lock(home: &Path, id: &str) -> Result<Option<duduclaw_core::fs_lock::FileLockGuard>, String> {
    if !valid_id(id) { return Err("invalid Drive watch id".into()); }
    let dir = home.join("drive_watch/locks");
    std::fs::create_dir_all(&dir).map_err(|_| "cannot create Drive watch lock")?;
    match duduclaw_core::fs_lock::lock_exclusive_within(&dir.join(id), std::time::Duration::ZERO) {
        Ok(lock) => Ok(Some(lock)),
        Err(e) if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) => Ok(None),
        Err(_) => Err("cannot lock Drive watch".into()),
    }
}
