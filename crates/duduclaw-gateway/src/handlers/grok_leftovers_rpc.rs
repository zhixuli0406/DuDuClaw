//! Explicit cleanup of pre-isolation Grok data. No client-supplied paths,
//! content reads, prefix matching, or automatic deletion.
use super::*;
use crate::fs_safe::{EntryKind, SafeDir};
use duduclaw_auth::acl::ContextOrigin;
use duduclaw_auth::mfa::{MigrationConfirmationSession, PasswordOnlyStepUpError};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Mutex, OnceLock};

const REFUSED: &str = "只有目前登入的管理員可以查看或清除 Grok 舊紀錄。";
const FAILED: &str = "無法安全完成這次操作，請重新掃描後再試。";
/// A symlink, special file, or hard link. The target is left in place.
const UNSAFE: &str = "unsafe";
const TTL: std::time::Duration = std::time::Duration::from_secs(300);
const MAX_ENTRIES: usize = 100_000;

pub(super) fn owns(method: &str) -> bool {
    method.split('.').next() == Some("grok_leftovers")
        || method.split('.').take(2).eq(["system", "grok_leftovers"])
}

fn dashboard_actor(ctx: &UserContext) -> Result<(), &'static str> {
    if ctx.origin != ContextOrigin::DashboardSession || ctx.member_key_id.is_some()
        || !ctx.is_admin() || ctx.must_change_password || ctx.user_id == "system" {
        return Err(REFUSED);
    }
    Ok(())
}

fn authorize_purge(ctx: &UserContext, proof: Option<&MigrationConfirmationSession>, csrf: &[u8; 32], now: i64)
    -> Result<(), &'static str> {
    dashboard_actor(ctx)?;
    super::isolation_connectors_rpc::authorize_step_up(proof, &ctx.user_id, csrf, now)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
struct Counts { directories: u64, files: u64, bytes: u64 }
impl Counts {
    fn add(&mut self, other: &Self) {
        self.directories += other.directories;
        self.files += other.files;
        self.bytes += other.bytes;
    }
}

#[derive(serde::Serialize)]
struct Row { agent_id: String, kind: &'static str, counts: Counts }

struct DirIdentity {
    path: String,
    dev: u64,
    ino: u64,
}

struct Target {
    // Pinned at scan time. Purge never reconstructs a target from RPC input.
    parent: SafeDir,
    name: String,
    manifest: Vec<String>,
    /// Directory identities recorded at scan, relative to the target root.
    /// `path` is empty for the target directory itself.
    identities: Vec<DirIdentity>,
    counts: Counts,
}
struct Scan {
    targets: Vec<Target>,
    rows: Vec<Row>,
    total: Counts,
    memory_unverified: bool,
    /// A link or shared file was seen. That folder is not a purge target.
    links_refused: bool,
}
struct Ticket {
    home: PathBuf,
    user: String,
    session: String,
    epoch: u64,
    created: Instant,
    /// Test-only expiry. Production freshness is `created + TTL`.
    #[cfg(test)]
    force_expired: bool,
    scan: Scan,
}

fn ticket_live(ticket: &Ticket) -> bool {
    #[cfg(test)]
    if ticket.force_expired {
        return false;
    }
    ticket.created.elapsed() < TTL
}

fn is_purge(method: &str) -> bool {
    matches!(method, "grok_leftovers.purge" | "system.grok_leftovers.purge")
}

fn method_is_scan(method: &str) -> bool {
    matches!(method, "grok_leftovers.scan" | "system.grok_leftovers.scan")
}

const PURGE_REFUSED: &str = "grok_leftovers.purge_refused";
const REFUSAL_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);
/// Cap on open (actor, reason) windows, not distinct actors.
const MAX_REFUSAL_ACTORS: usize = 256;

type RefusalKey = (String, &'static str);

struct RefusalWindow {
    actor: String,
    /// `home.join("users.db")` captured when the window opened. Summaries are
    /// written here even if the actor row is gone or another home evicts it.
    db_path: PathBuf,
    started: Instant,
    seq: u64,
    /// Refusals after the one already appended for this window.
    suppressed: u64,
    reasons: BTreeMap<&'static str, u64>,
}

struct RefusalState {
    next_seq: u64,
    windows: HashMap<RefusalKey, RefusalWindow>,
}

struct PendingRefusal {
    db_path: PathBuf,
    actor: String,
    detail: String,
}

fn refusal_state() -> &'static Mutex<RefusalState> {
    static STATE: OnceLock<Mutex<RefusalState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(RefusalState { next_seq: 0, windows: HashMap::new() }))
}

fn users_db_path(home: &Path) -> PathBuf {
    home.join("users.db")
}

fn refusal_event_detail(reason: &str) -> String {
    json!({ "reason": reason, "count": 1u64 }).to_string()
}

fn refusal_summary_detail(window: &RefusalWindow) -> String {
    json!({
        "reason": "suppressed",
        "count": window.suppressed,
        "reasons": window.reasons,
    }).to_string()
}

fn pending_summaries(windows: Vec<RefusalWindow>) -> Vec<PendingRefusal> {
    let mut rows = Vec::new();
    for window in windows {
        if window.suppressed == 0 {
            continue;
        }
        rows.push(PendingRefusal {
            db_path: window.db_path.clone(),
            actor: window.actor.clone(),
            detail: refusal_summary_detail(&window),
        });
    }
    rows
}

/// SQLite runs only after `refusal_state` is released. A summary is written to
/// the users.db stored on the window, including when that actor no longer exists.
fn write_refusal_details(preferred: Option<(&UserDb, &Path)>, rows: Vec<PendingRefusal>) {
    for row in rows {
        if let Some((db, path)) = preferred {
            if path == row.db_path.as_path() {
                let _ = db.log_action(Some(&row.actor), PURGE_REFUSED, None, Some(&row.detail), None);
                continue;
            }
        }
        if let Ok(opened) = UserDb::new(&row.db_path) {
            let _ = opened.log_action(Some(&row.actor), PURGE_REFUSED, None, Some(&row.detail), None);
        }
    }
}

fn take_seq(state: &mut RefusalState) -> u64 {
    let seq = state.next_seq;
    state.next_seq = state.next_seq.saturating_add(1);
    seq
}

/// Remove oldest windows until one slot is free. The caller writes summaries
/// after releasing the registry lock. Counts are not dropped when the actor
/// is missing from the caller's users.db.
fn drain_oldest_refusals(state: &mut RefusalState) -> Vec<RefusalWindow> {
    let mut evicted = Vec::new();
    while state.windows.len() >= MAX_REFUSAL_ACTORS {
        let oldest = state.windows.iter()
            .min_by_key(|(_, window)| (window.started, window.seq))
            .map(|(key, _)| key.clone());
        let Some(key) = oldest else { break };
        match state.windows.remove(&key) {
            Some(window) => evicted.push(window),
            None => break,
        }
    }
    evicted
}

/// Append one summary for each closed window recorded against `home`'s users.db.
/// Open windows stay. Another home's window stays until that home flushes or
/// this map evicts it (the summary still goes to the recorded users.db).
fn flush_expired_refusal_windows(db: &UserDb, home: &Path, now: Instant) {
    let db_path = users_db_path(home);
    let pending = {
        let Ok(mut state) = refusal_state().lock() else { return };
        let expired: Vec<RefusalKey> = state.windows.iter()
            .filter(|(_, window)| window.db_path == db_path
                && now.saturating_duration_since(window.started) >= REFUSAL_WINDOW)
            .map(|(key, _)| key.clone())
            .collect();
        let mut closed = Vec::new();
        for key in expired {
            if let Some(window) = state.windows.remove(&key) {
                closed.push(window);
            }
        }
        pending_summaries(closed)
    };
    write_refusal_details(Some((db, db_path.as_path())), pending);
}

fn note_scan_purge_or_doctor(method: &str, db: &UserDb, home: &Path) {
    if method_is_scan(method) || is_purge(method) {
        flush_expired_refusal_windows(db, home, Instant::now());
    }
}

/// The first refusal of each (actor, reason) in a 60s window is appended
/// immediately. Later refusals of that pair only increment memory. The next
/// refusal after the window, or a scan/purge/doctor flush, appends one summary
/// and starts a fresh window. The registry lock does not cover the SQLite write.
fn audit_purge_refusal_at(db: &UserDb, home: &Path, user: &str, reason: &'static str, now: Instant) {
    let db_path = users_db_path(home);
    let pending = {
        let Ok(mut state) = refusal_state().lock() else {
            let detail = refusal_event_detail(reason);
            let _ = db.log_action(Some(user), PURGE_REFUSED, None, Some(&detail), None);
            return;
        };
        let key: RefusalKey = (user.to_owned(), reason);
        if state.windows.get(&key).is_some_and(|window| now.saturating_duration_since(window.started) < REFUSAL_WINDOW) {
            let window = state.windows.get_mut(&key).expect("window present");
            window.suppressed = window.suppressed.saturating_add(1);
            let count = window.reasons.entry(reason).or_insert(0);
            *count = count.saturating_add(1);
            return;
        }
        let mut closed = Vec::new();
        if let Some(window) = state.windows.remove(&key) {
            closed.push(window);
        }
        closed.extend(drain_oldest_refusals(&mut state));
        let seq = take_seq(&mut state);
        state.windows.insert(key, RefusalWindow {
            actor: user.to_owned(),
            db_path: db_path.clone(),
            started: now,
            seq,
            suppressed: 0,
            reasons: BTreeMap::new(),
        });
        pending_summaries(closed)
    };
    write_refusal_details(Some((db, db_path.as_path())), pending);
    let detail = refusal_event_detail(reason);
    let _ = db.log_action(Some(user), PURGE_REFUSED, None, Some(&detail), None);
}

fn audit_purge_refusal(db: &UserDb, home: &Path, user: &str, reason: &'static str) {
    audit_purge_refusal_at(db, home, user, reason, Instant::now());
}

fn audit_session_failure(db: &UserDb, user: &str) {
    let detail = refusal_event_detail("session");
    let _ = db.log_action(Some(user), "grok_leftovers.session_for_failed", None, Some(&detail), None);
}

fn audit_step_up_kind(db: &UserDb, user: &str, action: &str, kind: &str, reason: Option<&str>) {
    let detail = match reason {
        Some(reason) => json!({ "step_up": kind, "reason": reason }).to_string(),
        None => json!({ "step_up": kind }).to_string(),
    };
    let _ = db.log_action(Some(user), action, None, Some(&detail), None);
}

// One message for a wrong password, a throttled attempt and an unavailable
// check, so the reply never tells a session holder which of the three it was.
const PASSWORD_STEP_UP_FAILED: &str = "無法完成密碼驗證：密碼不正確、嘗試次數過多，或暫時無法驗證。請稍後再試。沒有刪除任何檔案。";

fn is_step_up(method: &str) -> bool {
    matches!(method, "grok_leftovers.step_up" | "system.grok_leftovers.step_up")
}
const PASSWORD_STEP_UP_TOTP: &str = "這個帳號已設定驗證碼，請改用密碼與驗證碼。沒有刪除任何檔案。";

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PasswordStepUpRequest { password: String }
fn tickets() -> &'static Mutex<HashMap<String, Ticket>> {
    static TICKETS: OnceLock<Mutex<HashMap<String, Ticket>>> = OnceLock::new();
    TICKETS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn optional_dir(path: &Path) -> std::io::Result<Option<SafeDir>> {
    match SafeDir::open_nofollow(path, false) {
        Ok(dir) => Ok(Some(dir)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// A symlink, junction, or permission failure on one Grok root. The caller
/// skips that root. Other I/O errors still fail the scan.
fn root_open_refused(error: &std::io::Error) -> bool {
    if error.kind() == std::io::ErrorKind::PermissionDenied {
        return true;
    }
    // `ErrorKind::FilesystemLoop` is still unstable (`io_error_more`). Match the
    // errno instead so stable Unix builds keep refusing symlink loops.
    #[cfg(unix)]
    if error.raw_os_error() == Some(libc::ELOOP) {
        return true;
    }
    false
}

fn bounded_entries(dir: &SafeDir, remaining: &mut usize) -> Result<Vec<crate::fs_safe::EntryInfo>, String> {
    let (entries, more) = dir.list_bounded(*remaining).map_err(|_| FAILED)?;
    if more || entries.len() > *remaining { return Err(FAILED.into()); }
    *remaining -= entries.len();
    Ok(entries)
}

#[derive(Debug)]
enum Noted { Dir, File }

/// Classify one listing entry. `Other` (including a nameless listing failure)
/// is unsafe before any per-name metadata call: an empty name makes `modified`
/// fail closed for the whole scan.
fn note_entry(dir: &SafeDir, entry: &crate::fs_safe::EntryInfo, manifest: &mut Vec<String>) -> Result<Noted, String> {
    if entry.kind == EntryKind::Other || entry.name.is_empty() {
        return Err(UNSAFE.into());
    }
    let modified = dir.modified(&entry.name).map_err(|_| FAILED)?;
    match entry.kind {
        EntryKind::Dir => {
            manifest.push(format!("{:?}:{}:{}:{:?}", entry.kind, entry.name, entry.size, modified));
            Ok(Noted::Dir)
        }
        EntryKind::File if entry.nlink == 1 => {
            manifest.push(format!("{:?}:{}:{}:{:?}", entry.kind, entry.name, entry.size, modified));
            Ok(Noted::File)
        }
        _ => Err(UNSAFE.into()),
    }
}

fn child_rel(parent: &str, name: &str) -> Result<String, String> {
    if name.is_empty() || name.contains('/') || name.contains('\\') {
        return Err(UNSAFE.into());
    }
    if parent.is_empty() {
        return Ok(name.to_string());
    }
    if parent.len().saturating_add(1).saturating_add(name.len()) > 4096 {
        return Err(FAILED.into());
    }
    Ok(format!("{parent}/{name}"))
}

fn record_dir(dir: &SafeDir, rel: &str, manifest: &mut Vec<String>, identities: &mut Vec<DirIdentity>)
    -> Result<(u64, u64), String> {
    // Unix: device + inode. Windows: volume serial + file index from the pinned
    // handle. A platform without that identity fails closed (no timestamp fallback).
    let (dev, ino) = dir.identity().map_err(|_| FAILED)?;
    manifest.push(format!("dir:{dev}:{ino}"));
    identities.push(DirIdentity { path: rel.to_string(), dev, ino });
    Ok((dev, ino))
}

/// Same directory as the scan, and on the parent's device. A mount swap fails closed.
fn accept_dir(expected_dev: u64, expected_ino: u64, actual_dev: u64, actual_ino: u64, parent_dev: Option<u64>)
    -> Result<(), String> {
    if actual_dev != expected_dev || actual_ino != expected_ino {
        return Err(FAILED.into());
    }
    if parent_dev.is_some_and(|dev| dev != actual_dev) {
        return Err(FAILED.into());
    }
    Ok(())
}

// Metadata only. A link or special file invalidates the whole target.
// The manifest also detects replacements between scan and confirmation.
// `parent_dev` refuses a directory that sits on another device than its parent.
fn inventory(dir: &SafeDir, rel: &str, depth: usize, remaining: &mut usize, manifest: &mut Vec<String>,
    identities: &mut Vec<DirIdentity>, parent_dev: Option<u64>) -> Result<Counts, String> {
    if depth > 64 { return Err(FAILED.into()); }
    let (dev, _ino) = record_dir(dir, rel, manifest, identities)?;
    if parent_dev.is_some_and(|parent| parent != dev) {
        return Err(UNSAFE.into());
    }
    let mut result = Counts { directories: 1, ..Counts::default() };
    for entry in bounded_entries(dir, remaining)? {
        // First-level names are session UUIDs. An active one stays out of the
        // manifest so the purge precheck matches `remove_target`.
        if depth == 0 && entry.kind == EntryKind::Dir && active_grok_session(&entry.name) {
            continue;
        }
        match note_entry(dir, &entry, manifest)? {
            Noted::Dir => {
                let child = dir.child_dir(&entry.name, false).map_err(|_| FAILED)?.ok_or(FAILED)?;
                let child_rel = child_rel(rel, &entry.name)?;
                result.add(&inventory(&child, &child_rel, depth + 1, remaining, manifest, identities, Some(dev))?);
            }
            Noted::File => {
                result.files += 1;
                result.bytes = result.bytes.checked_add(entry.size).ok_or(FAILED)?;
            }
        }
    }
    manifest.push("end".into());
    Ok(result)
}

/// A real directory, or absence. A link or special file is `UNSAFE` and is
/// not opened.
fn owned_dir(parent: &SafeDir, name: &str) -> Result<Option<SafeDir>, String> {
    match parent.entry(name).map_err(|_| FAILED)? {
        None => Ok(None),
        Some(entry) if entry.kind == EntryKind::Dir => {
            parent.child_dir(name, false).map_err(|_| FAILED.to_string())
        }
        Some(_) => Err(UNSAFE.into()),
    }
}

fn skip_unsafe(scan: &mut Scan, result: Result<Option<SafeDir>, String>) -> Result<Option<SafeDir>, String> {
    match result {
        Err(e) if e == UNSAFE => {
            scan.links_refused = true;
            Ok(None)
        }
        other => other,
    }
}

fn scan(home: &Path, user_home: &Path, override_home: Option<&str>) -> Result<Scan, String> {
    let mut scan = Scan {
        targets: vec![], rows: vec![], total: Counts::default(),
        memory_unverified: false, links_refused: false,
    };
    let Some(home_dir) = optional_dir(home).map_err(|_| FAILED)? else { return Err(FAILED.into()); };
    let Some(agents) = skip_unsafe(&mut scan, owned_dir(&home_dir, "agents"))? else { return Ok(scan); };
    let mut remaining = MAX_ENTRIES;
    let mut seen = BTreeSet::new();
    for agent in bounded_entries(&agents, &mut remaining)? {
        if agent.kind != EntryKind::Dir || !duduclaw_core::is_valid_agent_id(&agent.name)
            || duduclaw_core::is_internal_agent_dir(&agent.name) { continue; }
        let Some(agent_dir) = skip_unsafe(&mut scan, owned_dir(&agents, &agent.name))? else { continue; };
        match agent_dir.entry("agent.toml").map_err(|_| FAILED)? {
            Some(entry) if entry.kind == EntryKind::File && entry.nlink == 1 => {}
            // A link or shared marker is not an employee. Leave the folder and say so.
            Some(_) => {
                scan.links_refused = true;
                continue;
            }
            None => continue,
        }
        let cwd = home.join("agents").join(&agent.name);
        let encoded = crate::runtime::grok::session_files::encoded_cwd(&cwd).map_err(|_| FAILED)?;
        let configured = crate::runtime::grok::session_files::grok_home(user_home, override_home, &cwd);
        // Old installations used both the host home and an agent-local home.
        for root in BTreeSet::from([user_home.join(".grok"), configured, cwd.join(".grok")]) {
            if !seen.insert((root.clone(), encoded.clone())) { continue; }
            let root_dir = match optional_dir(&root) {
                Ok(Some(dir)) => dir,
                Ok(None) => continue,
                Err(error) if root_open_refused(&error) => {
                    scan.links_refused = true;
                    continue;
                }
                Err(_) => return Err(FAILED.into()),
            };
            // Grok memory-v2 uses a repository identity (shared across clones),
            // not encoded cwd. Until that mapping has verified ownership evidence,
            // report incomplete coverage and never guess a slug/hash to delete.
            if let Some(memory) = skip_unsafe(&mut scan, owned_dir(&root_dir, "memory-v2"))? {
                if let Some(workspaces) = skip_unsafe(&mut scan, owned_dir(&memory, "workspaces"))? {
                    let (entries, _) = workspaces.list_bounded(1).map_err(|_| FAILED)?;
                    scan.memory_unverified |= !entries.is_empty();
                }
            }
            let Some(sessions) = skip_unsafe(&mut scan, owned_dir(&root_dir, "sessions"))? else { continue; };
            let Some(target) = skip_unsafe(&mut scan, owned_dir(&sessions, &encoded))? else { continue; };
            let mut manifest = vec![];
            let mut identities = vec![];
            let parent_dev = sessions.identity().map_err(|_| FAILED)?.0;
            match inventory(&target, "", 0, &mut remaining, &mut manifest, &mut identities, Some(parent_dev)) {
                Err(e) if e == UNSAFE => scan.links_refused = true,
                Err(e) => return Err(e),
                Ok(counts) => {
                    scan.total.add(&counts);
                    scan.rows.push(Row { agent_id: agent.name.clone(), kind: "sessions", counts: counts.clone() });
                    scan.targets.push(Target {
                        parent: sessions, name: encoded.clone(), manifest, identities, counts,
                    });
                    if scan.targets.len() > 256 { return Err(FAILED.into()); }
                }
            }
        }
    }
    Ok(scan)
}

fn current_scan(home: &Path) -> Result<Scan, String> {
    let user_home = crate::runtime::grok::resolve_user_home(home, std::env::var("HOME").ok().as_deref());
    scan(home, &user_home, std::env::var("GROK_HOME").ok().as_deref())
}

fn check_target(target: &Target) -> Result<(), String> {
    let dir = target.parent.child_dir(&target.name, false).map_err(|_| FAILED)?.ok_or(FAILED)?;
    let parent_dev = target.parent.identity().map_err(|_| FAILED)?.0;
    let mut manifest = vec![];
    let mut identities = vec![];
    let mut remaining = MAX_ENTRIES;
    let counts = inventory(&dir, "", 0, &mut remaining, &mut manifest, &mut identities, Some(parent_dev))
        .map_err(|_| FAILED)?;
    if counts != target.counts || manifest != target.manifest { return Err(FAILED.into()); }
    Ok(())
}

// Count only successful unlinks, including partial failure. A link or shared
// file stops this folder; the entry is left in place and is never opened.
// Each opened directory must still be the scanned (dev, ino) / (serial, index)
// and must stay on its parent's device.
fn identity_map(identities: &[DirIdentity]) -> HashMap<String, (u64, u64)> {
    identities.iter().map(|item| (item.path.clone(), (item.dev, item.ino))).collect()
}

fn active_grok_session(name: &str) -> bool {
    crate::runtime::grok::session_files::is_active(name)
}

fn remove_target(parent: &SafeDir, name: &str, rel: &str, identities: &HashMap<String, (u64, u64)>, depth: usize,
    deleted: &mut Counts, remaining: &mut usize, removed_dirs: &mut Vec<String>) -> Result<(), String> {
    if depth > 64 { return Err(FAILED.into()); }
    let parent_dev = parent.identity().map_err(|_| FAILED)?.0;
    let dir = parent.child_dir(name, false).map_err(|_| FAILED)?.ok_or(FAILED)?;
    let (dev, ino) = dir.identity().map_err(|_| FAILED)?;
    let (expected_dev, expected_ino) = identities.get(rel).ok_or(FAILED)?;
    accept_dir(*expected_dev, *expected_ino, dev, ino, Some(parent_dev))?;
    let mut kept_active = false;
    for entry in bounded_entries(&dir, remaining)? {
        if depth == 0 && entry.kind == EntryKind::Dir && active_grok_session(&entry.name) {
            kept_active = true;
            continue;
        }
        match entry.kind {
            EntryKind::Dir => {
                let child_rel = child_rel(rel, &entry.name)?;
                remove_target(&dir, &entry.name, &child_rel, identities, depth + 1, deleted, remaining, removed_dirs)?;
                // First-level names are the session UUIDs under this encoded cwd.
                // Nested directories are not ledger keys. Active UUIDs are not removed.
                if depth == 0 {
                    removed_dirs.push(entry.name.clone());
                }
            }
            EntryKind::File if entry.nlink == 1 => {
                // Re-check immediately. unlinkat does not follow, and a link
                // that appeared after the listing is left in place.
                match dir.entry(&entry.name).map_err(|_| FAILED)? {
                    Some(fresh) if fresh.kind == EntryKind::File && fresh.nlink == 1 => {
                        dir.remove_file(&entry.name).map_err(|_| FAILED)?;
                        deleted.files += 1;
                        deleted.bytes = deleted.bytes.checked_add(fresh.size).ok_or(FAILED)?;
                    }
                    _ => return Err(FAILED.into()),
                }
            }
            _ => return Err(FAILED.into()),
        }
    }
    drop(dir);
    // An active session still occupies this directory. Leave it in place.
    if kept_active {
        return Ok(());
    }
    parent.remove_empty_dir(name).map_err(|_| FAILED)?;
    deleted.directories += 1;
    Ok(())
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PurgeRequest { scan_id: String, step_up_csrf: [u8; 32] }

impl MethodHandler {
    pub(crate) async fn handle_grok_leftovers(&self, method: &str, params: Value, ctx: &UserContext) -> WsFrame {
        if dashboard_actor(ctx).is_err() {
            if is_purge(method) {
                if let Some(db) = self.user_db.read().await.clone() {
                    note_scan_purge_or_doctor(method, &db, &self.home_dir);
                    audit_purge_refusal(&db, &self.home_dir, &ctx.user_id, "role");
                }
            }
            return WsFrame::error_response("", REFUSED);
        }
        let Some(db) = self.user_db.read().await.clone() else { return WsFrame::error_response("", REFUSED); };
        note_scan_purge_or_doctor(method, &db, &self.home_dir);
        let session = match crate::google_personal::session_for(&ctx.user_id) {
            Ok(session) => session,
            Err(_) => {
                audit_session_failure(&db, &ctx.user_id);
                return WsFrame::error_response("", REFUSED);
            }
        };
        // Password step-up spends the shared dashboard step-up budget (the
        // login limiter under the UNSPECIFIED key: 5 per 15 minutes per account,
        // separate from /api/login), like the other dashboard step-ups.
        // Throttled attempts are not audited, so a held session cannot flood
        // the audit log.
        if is_step_up(method) && !crate::server::check_login_rate_limit(
            std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED), &ctx.email) {
            return WsFrame::error_response("", PASSWORD_STEP_UP_FAILED);
        }
        let (home, ctx, method) = (self.home_dir.clone(), ctx.clone(), method.to_owned());
        match tokio::task::spawn_blocking(move || serve(&home, &db, &ctx, &session, &method, params)).await {
            Ok(Ok(value)) => WsFrame::ok_response("", value),
            Ok(Err(e)) => WsFrame::error_response("", &e),
            Err(_) => WsFrame::error_response("", FAILED),
        }
    }
}

enum TakeError { Refusal(&'static str), Unavailable }

fn take_ticket(home: &Path, user: &str, session: &str, epoch: u64, scan_id: &str) -> Result<Ticket, TakeError> {
    let mut cache = tickets().lock().map_err(|_| TakeError::Unavailable)?;
    let refusal = match cache.get(scan_id) {
        Some(ticket) if ticket.home == home && ticket.user == user && ticket.session == session && ticket.epoch == epoch => {
            if ticket_live(ticket) { None } else { Some("expired_ticket") }
        }
        _ => Some("invalid_ticket"),
    };
    // Drop every expired ticket, including ones this call did not ask for,
    // so pinned directory handles are released without waiting for the next scan.
    cache.retain(|_, ticket| ticket_live(ticket));
    if let Some(reason) = refusal {
        return Err(TakeError::Refusal(reason));
    }
    cache.remove(scan_id).ok_or(TakeError::Refusal("invalid_ticket"))
}

fn serve_password_step_up(db: &UserDb, ctx: &UserContext, session: &str, params: Value) -> Result<Value, String> {
    let input: PasswordStepUpRequest = serde_json::from_value(params).map_err(|_| FAILED)?;
    let now = Utc::now().timestamp();
    match db.issue_password_only_step_up(&ctx.user_id, session, ctx.credential_epoch, &input.password, now) {
        Ok(proof) => {
            let detail = json!({ "step_up": "password" }).to_string();
            if db.log_action(Some(&ctx.user_id), "grok_leftovers.step_up", None, Some(&detail), None).is_err() {
                let _ = db.discard_password_only_proofs(&ctx.user_id);
                return Err(FAILED.into());
            }
            Ok(json!({ "verified": true, "step_up_csrf": proof.csrf, "step_up": "password" }))
        }
        Err(PasswordOnlyStepUpError::WrongPassword) => {
            audit_step_up_kind(db, &ctx.user_id, "grok_leftovers.step_up_failed", "password", Some("wrong_password"));
            Err(PASSWORD_STEP_UP_FAILED.into())
        }
        Err(PasswordOnlyStepUpError::FactorPresent) => {
            audit_step_up_kind(db, &ctx.user_id, "grok_leftovers.step_up_failed", "password", Some("totp_configured"));
            Err(PASSWORD_STEP_UP_TOTP.into())
        }
        Err(PasswordOnlyStepUpError::Unavailable) => {
            audit_step_up_kind(db, &ctx.user_id, "grok_leftovers.step_up_failed", "password", Some("unavailable"));
            Err(PASSWORD_STEP_UP_FAILED.into())
        }
    }
}

fn serve(home: &Path, db: &UserDb, ctx: &UserContext, session: &str, method: &str, params: Value) -> Result<Value, String> {
    // Role and live-admin failures on purge are audited here. `handle` returns
    // before `serve` when the actor check fails, so that path is not audited twice.
    if let Err(error) = dashboard_actor(ctx) {
        if is_purge(method) {
            audit_purge_refusal(db, home, &ctx.user_id, "role");
        }
        return Err(error.into());
    }
    if let Err(error) = super::system_update_config::require_live_admin_at_commit(home, ctx) {
        if is_purge(method) {
            audit_purge_refusal(db, home, &ctx.user_id, "role");
        }
        return Err(error);
    }
    match method {
        "grok_leftovers.scan" | "system.grok_leftovers.scan" => {
            if !params.as_object().is_some_and(|p| p.is_empty()) { return Err(FAILED.into()); }
            let scan = current_scan(home)?;
            // True when any second factor exists. Password-only purge is offered
            // only when this is false, so a TOTP (or other MFA) admin cannot
            // downgrade by ignoring the code field.
            let totp_configured = db.mfa_active(&ctx.user_id).map_err(|_| FAILED)?;
            let id = uuid::Uuid::new_v4().to_string();
            let result = json!({ "scan_id": id, "rows": scan.rows, "total": scan.total,
                "memory_unverified": scan.memory_unverified, "links_refused": scan.links_refused,
                "expires_in_seconds": 300, "totp_configured": totp_configured });
            let mut cache = tickets().lock().map_err(|_| FAILED)?;
            cache.retain(|_, ticket| ticket_live(ticket)
                && !(ticket.home == home && ticket.user == ctx.user_id && ticket.session == session));
            if cache.len() >= 16 { return Err(FAILED.into()); }
            cache.insert(id, Ticket { home: home.to_owned(), user: ctx.user_id.clone(), session: session.into(),
                epoch: ctx.credential_epoch, created: Instant::now(),
                #[cfg(test)]
                force_expired: false,
                scan });
            Ok(result)
        }
        "grok_leftovers.step_up" | "system.grok_leftovers.step_up" => {
            serve_password_step_up(db, ctx, session, params)
        }
        "grok_leftovers.purge" | "system.grok_leftovers.purge" => {
            let input: PurgeRequest = serde_json::from_value(params).map_err(|_| FAILED)?;
            let totp_configured = match db.mfa_active(&ctx.user_id) {
                Ok(active) => active,
                Err(_) => {
                    audit_purge_refusal(db, home, &ctx.user_id, "step_up");
                    return Err(REFUSED.into());
                }
            };
            let authorize_totp = || -> Result<(), String> {
                if let Err(error) = super::system_update_config::require_live_admin_at_commit(home, ctx) {
                    audit_purge_refusal(db, home, &ctx.user_id, "role");
                    return Err(error);
                }
                let now = Utc::now().timestamp();
                let proof = match db.migration_confirmation_session(&ctx.user_id, session, ctx.credential_epoch, now) {
                    Ok(proof) => proof,
                    Err(_) => {
                        audit_purge_refusal(db, home, &ctx.user_id, "step_up");
                        return Err(REFUSED.into());
                    }
                };
                if let Err(error) = authorize_purge(ctx, proof.as_ref(), &input.step_up_csrf, now) {
                    audit_purge_refusal(db, home, &ctx.user_id, "step_up");
                    return Err(error.into());
                }
                Ok(())
            };
            let recheck_admin = || -> Result<(), String> {
                if let Err(error) = super::system_update_config::require_live_admin_at_commit(home, ctx) {
                    audit_purge_refusal(db, home, &ctx.user_id, "role");
                    return Err(error);
                }
                dashboard_actor(ctx).map_err(|error| error.to_string())
            };
            // A TOTP admin always takes the existing password+TOTP proof.
            // Password-only proofs are deleted first so they cannot be reused
            // if MFA is removed later in the same TTL window.
            let step_up_kind = if totp_configured {
                if db.discard_password_only_proofs(&ctx.user_id).is_err() {
                    audit_purge_refusal(db, home, &ctx.user_id, "step_up");
                    return Err(REFUSED.into());
                }
                authorize_totp()?;
                "password+totp"
            } else {
                if let Err(error) = super::system_update_config::require_live_admin_at_commit(home, ctx) {
                    audit_purge_refusal(db, home, &ctx.user_id, "role");
                    return Err(error);
                }
                let now = Utc::now().timestamp();
                match db.password_only_confirmation_session(
                    &ctx.user_id, session, ctx.credential_epoch, &input.step_up_csrf, now,
                ) {
                    Ok(proof) => {
                        if let Err(error) = authorize_purge(ctx, Some(&proof), &input.step_up_csrf, now) {
                            audit_purge_refusal(db, home, &ctx.user_id, "step_up");
                            return Err(error.into());
                        }
                    }
                    Err(PasswordOnlyStepUpError::FactorPresent) => {
                        audit_step_up_kind(db, &ctx.user_id, "grok_leftovers.step_up_failed", "password", Some("totp_configured"));
                        audit_purge_refusal(db, home, &ctx.user_id, "step_up");
                        return Err(REFUSED.into());
                    }
                    Err(_) => {
                        audit_purge_refusal(db, home, &ctx.user_id, "step_up");
                        return Err(REFUSED.into());
                    }
                }
                "password"
            };
            let ticket = match take_ticket(home, &ctx.user_id, session, ctx.credential_epoch, &input.scan_id) {
                Ok(ticket) => ticket,
                Err(TakeError::Refusal(reason)) => {
                    audit_purge_refusal(db, home, &ctx.user_id, reason);
                    return Err(FAILED.into());
                }
                Err(TakeError::Unavailable) => return Err(FAILED.into()),
            };
            if step_up_kind == "password" {
                let now = Utc::now().timestamp();
                if let Err(error) = db.consume_password_only_step_up(
                    &ctx.user_id, session, ctx.credential_epoch, &input.step_up_csrf, now,
                ) {
                    if matches!(error, PasswordOnlyStepUpError::FactorPresent) {
                        audit_step_up_kind(db, &ctx.user_id, "grok_leftovers.step_up_failed", "password", Some("totp_configured"));
                    }
                    audit_purge_refusal(db, home, &ctx.user_id, "step_up");
                    return Err(REFUSED.into());
                }
            }
            // Preflight every target before deleting any. A changed tree needs
            // another scan and confirmation; the ticket is single-use.
            for target in &ticket.scan.targets {
                if let Err(error) = check_target(target) {
                    audit_purge_refusal(db, home, &ctx.user_id, "tree_changed");
                    return Err(error);
                }
            }
            let mut requested = serde_json::to_value(&ticket.scan.total).map_err(|_| FAILED)?;
            requested["step_up"] = json!(step_up_kind);
            db.log_action(Some(&ctx.user_id), "grok_leftovers.purge_requested", None,
                Some(&requested.to_string()), None).map_err(|_| FAILED)?;
            let mut deleted = Counts::default();
            let mut failed = false;
            let mut remaining = MAX_ENTRIES;
            for target in &ticket.scan.targets {
                let identities = identity_map(&target.identities);
                let mut removed_dirs = Vec::new();
                let gate = if step_up_kind == "password" { recheck_admin() } else { authorize_totp() };
                if gate.and_then(|_| check_target(target))
                    .and_then(|_| remove_target(&target.parent, &target.name, "", &identities, 0, &mut deleted, &mut remaining, &mut removed_dirs))
                    .and_then(|_| crate::runtime::grok::session_files::forget_removed_grok_spawns(home, &target.name, &removed_dirs))
                    .is_err() {
                    failed = true;
                    break;
                }
            }
            let mut result = json!({ "deleted": deleted, "complete": !failed,
                "memory_unverified": ticket.scan.memory_unverified, "links_refused": ticket.scan.links_refused,
                "audit_failed": false, "step_up": step_up_kind });
            let audit_failed = db.log_action(Some(&ctx.user_id), "grok_leftovers.purged", None,
                Some(&result.to_string()), None).is_err();
            if audit_failed {
                result["audit_failed"] = json!(true);
            }
            Ok(result)
        }
        _ => Err(REFUSED.into()),
    }
}

fn doctor_message(language: Option<&str>, scan: &Scan, found: bool) -> String {
    let (mut message, memory, links) = match language {
        Some("en") => (
            if found {
                format!("Old Grok data: {} folders, {} files, {} bytes. Review it on the health page before deleting.", scan.total.directories, scan.total.files, scan.total.bytes)
            } else {
                "No old Grok data from DuDuClaw employees.".to_string()
            },
            "Workspace memory could not be matched to an employee, so it was left in place.",
            "A link or shared file was found. Those folders were left in place.",
        ),
        Some("ja") | Some("ja-JP") => (
            if found {
                format!("古い Grok データ：フォルダー {}、ファイル {}、{} バイト。削除する前にシステム診断で内容を確認してください。", scan.total.directories, scan.total.files, scan.total.bytes)
            } else {
                "DuDuClaw の社員に対応する古い Grok データはありません。".to_string()
            },
            "ワークスペースメモリを社員のフォルダーと照合できなかったため、残しています。",
            "リンクまたは共有ファイルがあったため、そのフォルダーは残しています。",
        ),
        _ => (
            if found {
                format!("Grok 舊紀錄：{} 個資料夾、{} 個檔案、{} 位元組。刪除前請先在系統健康頁確認。", scan.total.directories, scan.total.files, scan.total.bytes)
            } else {
                "沒有屬於 DuDuClaw 員工的 Grok 舊紀錄。".to_string()
            },
            "工作區記憶對不上員工資料夾，所以保留。",
            "發現連結或共用檔案，那些資料夾已保留。",
        ),
    };
    if scan.memory_unverified {
        message.push(' ');
        message.push_str(memory);
    }
    if scan.links_refused {
        message.push(' ');
        message.push_str(links);
    }
    message
}

pub(super) async fn doctor_check(home: &Path) -> Value {
    let language = crate::prompt_identity::read_default_language(home).await;
    let path = home.to_owned();
    let result = tokio::task::spawn_blocking(move || {
        if let Ok(mut cache) = tickets().lock() {
            cache.retain(|_, ticket| ticket_live(ticket));
        }
        let db_path = path.join("users.db");
        if db_path.is_file() {
            if let Ok(db) = UserDb::new(&db_path) {
                flush_expired_refusal_windows(&db, &path, Instant::now());
            }
        }
        current_scan(&path)
    }).await;
    let (status, message) = match result {
        Ok(Ok(scan)) => {
            let found = scan.total.directories > 0 || scan.total.files > 0;
            let status = if found || scan.memory_unverified || scan.links_refused { "warn" } else { "pass" };
            let message = doctor_message(language.as_deref(), &scan, found);
            (status, message)
        }
        _ => ("warn", match language.as_deref() {
            Some("en") => "Grok leftovers could not be checked safely. Nothing was deleted.",
            Some("ja") | Some("ja-JP") => "Grok の旧データを安全に確認できませんでした。削除は行っていません。",
            _ => "無法安全檢查 Grok 舊紀錄，未刪除任何資料。",
        }.into()),
    };
    json!({ "name": "grok_leftovers", "status": status, "message": message, "can_repair": false })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::Digest;

    const SESSION: &str = "21100000-0000-4000-8000-000000000009";
    const CSRF: [u8; 32] = [7; 32];

    struct Fix {
        _root: crate::fs_safe::GatewayTestHome,
        home: PathBuf,
        user_home: PathBuf,
        handler: MethodHandler,
        db: Arc<UserDb>,
        admin: UserContext,
    }

    async fn fix() -> Fix {
        fix_with(true).await
    }

    async fn password_fix() -> Fix {
        fix_with(false).await
    }

    async fn fix_with(totp: bool) -> Fix {
        let root = crate::fs_safe::gateway_test_home();
        let user_home = root.path().to_path_buf();
        let home = user_home.join(".duduclaw");
        std::fs::create_dir_all(&home).unwrap();
        duduclaw_core::gateway_instance::acquire(&home).unwrap();
        let db = Arc::new(UserDb::new(&home.join("users.db")).unwrap());
        // Unique per fixture: the login limiter is process-wide and keyed by email.
        let email = format!("admin-{}@test.invalid", uuid::Uuid::new_v4().simple());
        let user = db.create_user(&email, "Admin", "test-password-123", UserRole::Admin).unwrap();
        let raw = rusqlite::Connection::open(home.join("users.db")).unwrap();
        if totp {
            raw.execute(
                "INSERT INTO mfa_credentials(user_id,secret_enc,last_step) VALUES(?1,'test-only-unusable-secret',0)",
                [&user.id],
            ).unwrap();
        }
        let mut admin = db.live_user_context(&user.id).unwrap().unwrap();
        admin.origin = ContextOrigin::DashboardSession;
        if totp {
            raw.execute(
                "INSERT INTO migration_dashboard_proofs(user_id,session_hash,epoch,verified_at,csrf) VALUES(?1,?2,?3,?4,?5)",
                rusqlite::params![
                    admin.user_id,
                    format!("{:x}", sha2::Sha256::digest(SESSION.as_bytes())),
                    admin.credential_epoch,
                    chrono::Utc::now().timestamp(),
                    CSRF.as_slice(),
                ],
            ).unwrap();
        }
        let handler = MethodHandler::new(home.clone()).await;
        handler.set_user_db(db.clone(), Arc::new(JwtConfig::new(b"grok-leftover-test-secret-1234567890"))).await;
        Fix { _root: root, home, user_home, handler, db, admin }
    }

    fn agent_dir(home: &Path, id: &str) -> PathBuf {
        let dir = home.join("agents").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent.toml"), "name = \"employee\"\n").unwrap();
        dir
    }

    fn session_dir(user_home: &Path, agent_dir: &Path) -> PathBuf {
        let encoded = crate::runtime::grok::session_files::encoded_cwd(agent_dir).unwrap();
        let dir = user_home.join(".grok").join("sessions").join(encoded);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    async fn call(fix: &Fix, ctx: &UserContext, method: &str, params: Value) -> WsFrame {
        crate::google_personal::DASHBOARD_SESSION.scope(
            Some((ctx.user_id.clone(), SESSION.into())),
            fix.handler.handle_grok_leftovers(method, params, ctx),
        ).await
    }

    fn denied(frame: WsFrame) {
        assert!(matches!(frame, WsFrame::Response { ok: false, .. }), "{frame:?}");
    }

    fn payload(frame: WsFrame) -> Value {
        match frame {
            WsFrame::Response { ok: true, payload: Some(value), .. } => value,
            other => panic!("expected a result, got {other:?}"),
        }
    }

    fn purge_body(scan_id: &str) -> Value {
        json!({ "scan_id": scan_id, "step_up_csrf": CSRF.to_vec() })
    }

    fn refusal_details(fix: &Fix) -> Vec<String> {
        fix.db.query_audit_log(Some(&fix.admin.user_id), Some("grok_leftovers.purge_refused"), 20)
            .unwrap()
            .into_iter()
            .filter_map(|entry| entry.detail)
            .collect()
    }

    #[tokio::test]
    async fn scan_lists_only_duduclaw_agent_dirs() {
        let fix = fix().await;
        let writer = agent_dir(&fix.home, "writer");
        let session = session_dir(&fix.user_home, &writer);
        std::fs::write(session.join("note.txt"), "TRANSCRIPT-SECRET").unwrap();
        let scratch = fix.home.join("agents").join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let scratch_note = session_dir(&fix.user_home, &scratch).join("draft.txt");
        std::fs::write(&scratch_note, "NOT-AN-EMPLOYEE").unwrap();
        let internal = agent_dir(&fix.home, "_cache");
        std::fs::write(session_dir(&fix.user_home, &internal).join("cache.txt"), "INTERNAL-SECRET").unwrap();
        let foreign = fix.user_home.join(".grok").join("sessions").join("personal-notes");
        std::fs::create_dir_all(&foreign).unwrap();
        std::fs::write(foreign.join("mine.txt"), "FOREIGN-SECRET").unwrap();
        let memory = fix.user_home.join(".grok").join("memory-v2").join("workspaces").join("repo");
        std::fs::create_dir_all(&memory).unwrap();
        std::fs::write(memory.join("fact.txt"), "MEMORY-SECRET").unwrap();

        let scan = payload(call(&fix, &fix.admin, "system.grok_leftovers.scan", json!({})).await);
        let text = scan.to_string();
        for secret in ["TRANSCRIPT-SECRET", "NOT-AN-EMPLOYEE", "INTERNAL-SECRET", "FOREIGN-SECRET", "MEMORY-SECRET"] {
            assert!(!text.contains(secret), "{text}");
        }
        assert_eq!(scan["rows"].as_array().unwrap().len(), 1);
        assert_eq!(scan["rows"][0]["agent_id"], "writer");
        assert_eq!(scan["rows"][0]["kind"], "sessions");
        assert_eq!(scan["total"]["files"], 1_u64);
        assert_eq!(scan["total"]["bytes"], "TRANSCRIPT-SECRET".len() as u64);
        assert_eq!(scan["memory_unverified"], true);
        assert_eq!(scan["links_refused"], false);
        assert!(scan.get("scan_id").and_then(Value::as_str).is_some_and(|id| !id.is_empty()));

        let purged = payload(call(&fix, &fix.admin, "system.grok_leftovers.purge", purge_body(scan["scan_id"].as_str().unwrap())).await);
        assert_eq!(purged["complete"], true);
        assert_eq!(purged["audit_failed"], false);
        assert_eq!(purged["deleted"]["files"], 1_u64);
        assert!(!session.join("note.txt").exists());
        assert_eq!(std::fs::read_to_string(foreign.join("mine.txt")).unwrap(), "FOREIGN-SECRET");
        assert_eq!(std::fs::read_to_string(memory.join("fact.txt")).unwrap(), "MEMORY-SECRET");
        assert_eq!(std::fs::read_to_string(&scratch_note).unwrap(), "NOT-AN-EMPLOYEE");
        let internal_note = fix.user_home.join(".grok/sessions")
            .join(crate::runtime::grok::session_files::encoded_cwd(&fix.home.join("agents/_cache")).unwrap())
            .join("cache.txt");
        assert_eq!(std::fs::read_to_string(internal_note).unwrap(), "INTERNAL-SECRET");
        let audit = fix.db.query_audit_log(Some(&fix.admin.user_id), Some("grok_leftovers.purged"), 10).unwrap();
        let detail = audit.first().unwrap().detail.as_deref().unwrap();
        assert!(detail.contains("\"files\":1") || detail.contains("\"files\": 1"));
        assert!(!detail.contains("TRANSCRIPT-SECRET"));
        assert!(!detail.contains("MEMORY-SECRET"));
        assert_eq!(super::super::dashboard_scope::minimum_role("system.grok_leftovers.scan"), Some(UserRole::Admin));
        assert_eq!(super::super::dashboard_scope::minimum_role("grok_leftovers.purge"), Some(UserRole::Admin));
    }

    #[tokio::test]
    async fn purge_requires_admin_step_up() {
        let fix = fix().await;
        let writer = agent_dir(&fix.home, "writer");
        let note = session_dir(&fix.user_home, &writer).join("note.txt");
        std::fs::write(&note, "keep").unwrap();
        let scan = payload(call(&fix, &fix.admin, "grok_leftovers.scan", json!({})).await);
        let scan_id = scan["scan_id"].as_str().unwrap().to_owned();
        denied(call(&fix, &fix.admin, "system.grok_leftovers.purge", json!({"scan_id": scan_id})).await);
        denied(call(&fix, &fix.admin, "system.grok_leftovers.purge", json!({"scan_id": scan_id, "step_up_csrf": ([8u8; 32].to_vec())})).await);
        let mut employee = fix.admin.clone();
        employee.role = UserRole::Employee;
        denied(call(&fix, &employee, "system.grok_leftovers.purge", purge_body(&scan_id)).await);
        let member = fix.db.create_user("member@test.invalid", "Member", "test-password-123", UserRole::Employee).unwrap();
        let mut member = fix.db.live_user_context(&member.id).unwrap().unwrap();
        member.origin = ContextOrigin::DashboardSession;
        denied(call(&fix, &member, "system.grok_leftovers.purge", purge_body(&scan_id)).await);
        let raw = rusqlite::Connection::open(fix.home.join("users.db")).unwrap();
        raw.execute("UPDATE migration_dashboard_proofs SET verified_at=0", []).unwrap();
        denied(call(&fix, &fix.admin, "system.grok_leftovers.purge", purge_body(&scan_id)).await);
        assert_eq!(std::fs::read_to_string(&note).unwrap(), "keep");
        assert!(fix.db.query_audit_log(Some(&fix.admin.user_id), Some("grok_leftovers.purge_requested"), 10).unwrap().is_empty());
        let details = refusal_details(&fix);
        assert!(details.iter().any(|detail| detail.contains("step_up")), "{details:?}");
        assert!(details.iter().any(|detail| detail.contains("role")), "{details:?}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn purge_never_follows_symlink() {
        use std::os::unix::fs::symlink;
        let fix = fix().await;
        let outside = fix.user_home.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("keep"), "OUTSIDE-SECRET").unwrap();
        let writer = agent_dir(&fix.home, "writer");
        let session = session_dir(&fix.user_home, &writer);
        std::fs::write(session.join("local.txt"), "local-body").unwrap();
        let linked = agent_dir(&fix.home, "linked");
        let encoded = crate::runtime::grok::session_files::encoded_cwd(&linked).unwrap();
        let link_path = fix.user_home.join(".grok").join("sessions").join(&encoded);
        symlink(&outside, &link_path).unwrap();

        let scan = payload(call(&fix, &fix.admin, "system.grok_leftovers.scan", json!({})).await);
        let text = scan.to_string();
        assert!(!text.contains("OUTSIDE-SECRET"), "{text}");
        assert!(!text.contains("local-body"), "{text}");
        assert_eq!(scan["links_refused"], true);
        assert_eq!(scan["rows"].as_array().unwrap().len(), 1);
        assert_eq!(scan["rows"][0]["agent_id"], "writer");
        symlink(outside.join("keep"), session.join("escape")).unwrap();
        denied(call(&fix, &fix.admin, "system.grok_leftovers.purge", purge_body(scan["scan_id"].as_str().unwrap())).await);
        assert_eq!(std::fs::read_to_string(outside.join("keep")).unwrap(), "OUTSIDE-SECRET");
        assert_eq!(std::fs::read_to_string(session.join("local.txt")).unwrap(), "local-body");
        assert!(link_path.symlink_metadata().unwrap().file_type().is_symlink());
    }

    #[tokio::test]
    async fn member_key_rejected() {
        let fix = fix().await;
        std::fs::write(fix.home.join("config.toml"), "[member_api_keys]\nenabled=true\nrate_per_minute=30\n").unwrap();
        let writer = agent_dir(&fix.home, "writer");
        let note = session_dir(&fix.user_home, &writer).join("note.txt");
        std::fs::write(&note, "keep").unwrap();
        let member = fix.db.create_user("member@test.invalid", "Member", "test-password-123", UserRole::Employee).unwrap();
        let member = fix.db.live_user_context(&member.id).unwrap().unwrap();
        let issued = fix.db.member_key_create(&member.user_id, "phone", 30, member.credential_epoch, false, &[]).unwrap();
        let key = crate::member_keys::authenticate(&fix.home, &fix.db, &issued.secret).unwrap();
        let frame = fix.handler.handle("system.grok_leftovers.scan", json!({}), &key).await;
        match frame {
            WsFrame::Response { ok: false, error: Some(error), .. } => {
                assert_eq!(error["code"], "member_key_forbidden");
            }
            other => panic!("expected a member-key refusal, got {other:?}"),
        }
        let mut admin_key = fix.admin.clone();
        admin_key.member_key_id = Some("member-key".into());
        denied(call(&fix, &admin_key, "system.grok_leftovers.purge", purge_body("no-such-scan")).await);
        assert_eq!(std::fs::read_to_string(&note).unwrap(), "keep");
    }

    #[test]
    fn accept_dir_refuses_a_different_directory_or_device() {
        accept_dir(1, 2, 1, 2, Some(1)).unwrap();
        assert!(accept_dir(1, 2, 1, 2, Some(9)).is_err(), "same id on another device");
        assert!(accept_dir(1, 2, 9, 2, Some(9)).is_err(), "device mismatch");
        assert!(accept_dir(1, 2, 1, 8, None).is_err(), "inode mismatch");
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn nameless_other_entry_is_unsafe_without_metadata() {
        let root = crate::fs_safe::gateway_test_home();
        let dir = SafeDir::open_nofollow(root.path(), false).unwrap();
        let entry = crate::fs_safe::EntryInfo {
            name: String::new(),
            kind: EntryKind::Other,
            size: 0,
            nlink: 1,
        };
        let mut manifest = Vec::new();
        assert_eq!(note_entry(&dir, &entry, &mut manifest).unwrap_err(), UNSAFE);
        assert!(manifest.is_empty(), "an unusable entry must not be recorded");
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn directory_identity_is_stable_for_the_pinned_handle() {
        let root = crate::fs_safe::gateway_test_home();
        let nested = root.path().join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        let dir = SafeDir::open_nofollow(&nested, false).unwrap();
        let first = dir.identity().expect("pinned directory identity");
        assert_eq!(dir.identity().unwrap(), first);
        assert_ne!(first.1, 0_u64, "inode or file index must be present");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn symlinked_grok_root_is_skipped() {
        use std::os::unix::fs::symlink;
        let fix = fix().await;
        let writer = agent_dir(&fix.home, "writer");
        let encoded = crate::runtime::grok::session_files::encoded_cwd(&writer).unwrap();
        let session = writer.join(".grok").join("sessions").join(encoded);
        std::fs::create_dir_all(&session).unwrap();
        std::fs::write(session.join("note.txt"), "local-body").unwrap();
        let outside = fix.user_home.join("outside-grok");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), "LINK-SECRET").unwrap();
        symlink(&outside, fix.user_home.join(".grok")).unwrap();

        let scan = payload(call(&fix, &fix.admin, "system.grok_leftovers.scan", json!({})).await);
        let text = scan.to_string();
        assert!(!text.contains("LINK-SECRET"), "{text}");
        assert_eq!(scan["links_refused"], true);
        assert!(scan["rows"].as_array().unwrap().iter().any(|row| row["agent_id"] == "writer"));
        assert_eq!(std::fs::read_to_string(outside.join("secret.txt")).unwrap(), "LINK-SECRET");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn other_kind_marks_that_folder_unsafe() {
        use std::os::unix::fs::symlink;
        let fix = fix().await;
        let outside = fix.user_home.join("outside-secret.txt");
        std::fs::write(&outside, "OTHER-SECRET").unwrap();
        let writer = agent_dir(&fix.home, "writer");
        let writer_session = session_dir(&fix.user_home, &writer);
        // A symlink is `EntryKind::Other`, the same class as a socket or fifo.
        // The encoded session path is too long for a Unix socket name.
        symlink(&outside, writer_session.join("escape")).unwrap();
        let editor = agent_dir(&fix.home, "editor");
        std::fs::write(session_dir(&fix.user_home, &editor).join("note.txt"), "editor-body").unwrap();

        let scan = payload(call(&fix, &fix.admin, "system.grok_leftovers.scan", json!({})).await);
        let text = scan.to_string();
        assert!(!text.contains("OTHER-SECRET"), "{text}");
        assert!(!text.contains("editor-body"), "{text}");
        assert_eq!(scan["links_refused"], true);
        let rows = scan["rows"].as_array().unwrap();
        assert!(rows.iter().any(|row| row["agent_id"] == "editor"));
        assert!(rows.iter().all(|row| row["agent_id"] != "writer"));
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "OTHER-SECRET");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn junction_grok_root_is_skipped() {
        struct UnlinkJunction<'a>(&'a std::path::Path);
        impl Drop for UnlinkJunction<'_> {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir(self.0);
            }
        }
        let fix = fix().await;
        let writer = agent_dir(&fix.home, "writer");
        let encoded = crate::runtime::grok::session_files::encoded_cwd(&writer).unwrap();
        let session = writer.join(".grok").join("sessions").join(encoded);
        std::fs::create_dir_all(&session).unwrap();
        std::fs::write(session.join("note.txt"), "local-body").unwrap();
        let outside = fix.user_home.join("outside-grok");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), "JUNCTION-SECRET").unwrap();
        let junction = fix.user_home.join(".grok");
        let output = std::process::Command::new("cmd").args(["/d", "/c", "mklink", "/J"])
            .arg(&junction).arg(&outside).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let _unlink = UnlinkJunction(&junction);

        let scan = payload(call(&fix, &fix.admin, "system.grok_leftovers.scan", json!({})).await);
        let text = scan.to_string();
        assert!(!text.contains("JUNCTION-SECRET"), "{text}");
        assert_eq!(scan["links_refused"], true);
        assert!(scan["rows"].as_array().unwrap().iter().any(|row| row["agent_id"] == "writer"));
        assert_eq!(std::fs::read_to_string(outside.join("secret.txt")).unwrap(), "JUNCTION-SECRET");
    }

    #[tokio::test]
    async fn purge_refuses_a_tampered_directory_identity() {
        let fix = fix().await;
        let writer = agent_dir(&fix.home, "writer");
        let note = session_dir(&fix.user_home, &writer).join("note.txt");
        std::fs::write(&note, "keep").unwrap();
        let encoded = crate::runtime::grok::session_files::encoded_cwd(&writer).unwrap();
        let scan = payload(call(&fix, &fix.admin, "system.grok_leftovers.scan", json!({})).await);
        let scan_id = scan["scan_id"].as_str().unwrap().to_owned();
        {
            let mut cache = tickets().lock().unwrap();
            let ticket = cache.get_mut(&scan_id).expect("scan ticket");
            let target = ticket.scan.targets.iter_mut().find(|target| target.name == encoded).expect("writer target");
            assert!(target.identities[0].path.is_empty(), "the first identity is the target root");
            target.identities[0].ino ^= 1;
        }
        let purged = payload(call(&fix, &fix.admin, "system.grok_leftovers.purge", purge_body(&scan_id)).await);
        assert_eq!(purged["complete"], false);
        assert_eq!(std::fs::read_to_string(&note).unwrap(), "keep");
    }

    #[tokio::test]
    async fn invalid_ticket_is_audited_and_leaves_the_real_ticket() {
        let fix = fix().await;
        let writer = agent_dir(&fix.home, "writer");
        let note = session_dir(&fix.user_home, &writer).join("note.txt");
        std::fs::write(&note, "keep").unwrap();
        let scan = payload(call(&fix, &fix.admin, "system.grok_leftovers.scan", json!({})).await);
        let scan_id = scan["scan_id"].as_str().unwrap().to_owned();
        denied(call(&fix, &fix.admin, "system.grok_leftovers.purge", purge_body("no-such-scan")).await);
        assert_eq!(std::fs::read_to_string(&note).unwrap(), "keep");
        let details = refusal_details(&fix);
        assert!(details.iter().any(|detail| detail.contains("invalid_ticket")), "{details:?}");
        let purged = payload(call(&fix, &fix.admin, "system.grok_leftovers.purge", purge_body(&scan_id)).await);
        assert_eq!(purged["complete"], true);
        assert!(!note.exists());
    }

    #[tokio::test]
    async fn tree_change_is_audited_before_deletion() {
        let fix = fix().await;
        let writer = agent_dir(&fix.home, "writer");
        let session = session_dir(&fix.user_home, &writer);
        let note = session.join("note.txt");
        std::fs::write(&note, "keep").unwrap();
        let scan = payload(call(&fix, &fix.admin, "system.grok_leftovers.scan", json!({})).await);
        std::fs::write(session.join("extra.txt"), "later").unwrap();
        denied(call(&fix, &fix.admin, "system.grok_leftovers.purge", purge_body(scan["scan_id"].as_str().unwrap())).await);
        assert_eq!(std::fs::read_to_string(&note).unwrap(), "keep");
        assert_eq!(std::fs::read_to_string(session.join("extra.txt")).unwrap(), "later");
        let details = refusal_details(&fix);
        assert!(details.iter().any(|detail| detail.contains("tree_changed")), "{details:?}");
        assert!(fix.db.query_audit_log(Some(&fix.admin.user_id), Some("grok_leftovers.purge_requested"), 10).unwrap().is_empty());
    }

    #[tokio::test]
    async fn final_audit_failure_still_reports_deleted_counts() {
        let fix = fix().await;
        let writer = agent_dir(&fix.home, "writer");
        let note = session_dir(&fix.user_home, &writer).join("note.txt");
        std::fs::write(&note, "gone").unwrap();
        let scan = payload(call(&fix, &fix.admin, "system.grok_leftovers.scan", json!({})).await);
        let raw = rusqlite::Connection::open(fix.home.join("users.db")).unwrap();
        raw.execute_batch(
            "CREATE TRIGGER block_grok_purged BEFORE INSERT ON auth_audit_log
             WHEN NEW.action = 'grok_leftovers.purged'
             BEGIN SELECT RAISE(ABORT, 'audit blocked'); END;",
        ).unwrap();
        let purged = payload(call(&fix, &fix.admin, "system.grok_leftovers.purge", purge_body(scan["scan_id"].as_str().unwrap())).await);
        assert_eq!(purged["audit_failed"], true);
        assert_eq!(purged["complete"], true);
        assert_eq!(purged["deleted"]["files"], 1_u64);
        assert!(!note.exists());
        assert!(fix.db.query_audit_log(Some(&fix.admin.user_id), Some("grok_leftovers.purged"), 10).unwrap().is_empty());
        assert_eq!(fix.db.query_audit_log(Some(&fix.admin.user_id), Some("grok_leftovers.purge_requested"), 10).unwrap().len(), 1);
    }

    #[tokio::test]
    async fn expired_ticket_is_dropped_without_deleting_another_users_ticket() {
        let fix = fix().await;
        let writer = agent_dir(&fix.home, "writer");
        let note = session_dir(&fix.user_home, &writer).join("note.txt");
        std::fs::write(&note, "keep").unwrap();
        let scan = payload(call(&fix, &fix.admin, "system.grok_leftovers.scan", json!({})).await);
        let scan_id = scan["scan_id"].as_str().unwrap().to_owned();
        let other_id = format!("other-{scan_id}");
        struct DropTicket(String);
        impl Drop for DropTicket {
            fn drop(&mut self) {
                if let Ok(mut cache) = tickets().lock() {
                    cache.remove(&self.0);
                }
            }
        }
        let _other = DropTicket(other_id.clone());
        {
            let mut cache = tickets().lock().unwrap();
            cache.get_mut(&scan_id).expect("scan ticket").force_expired = true;
            cache.insert(other_id.clone(), Ticket {
                home: fix.home.clone(),
                user: "someone-else".into(),
                session: "other-session".into(),
                epoch: 1,
                created: std::time::Instant::now(),
                force_expired: false,
                scan: Scan {
                    targets: vec![],
                    rows: vec![],
                    total: Counts::default(),
                    memory_unverified: false,
                    links_refused: false,
                },
            });
        }
        denied(call(&fix, &fix.admin, "system.grok_leftovers.purge", purge_body(&scan_id)).await);
        {
            let cache = tickets().lock().unwrap();
            assert!(cache.get(&scan_id).is_none(), "the expired ticket must release its handles");
            assert!(cache.contains_key(&other_id), "a live ticket for someone else stays");
        }
        let details = refusal_details(&fix);
        assert!(details.iter().any(|detail| detail.contains("expired_ticket")), "{details:?}");
        assert_eq!(std::fs::read_to_string(&note).unwrap(), "keep");
    }

    #[tokio::test]
    async fn doctor_check_drops_expired_tickets() {
        let fix = fix().await;
        let writer = agent_dir(&fix.home, "writer");
        let note = session_dir(&fix.user_home, &writer).join("note.txt");
        std::fs::write(&note, "keep").unwrap();
        let scan = payload(call(&fix, &fix.admin, "system.grok_leftovers.scan", json!({})).await);
        let scan_id = scan["scan_id"].as_str().unwrap().to_owned();
        tickets().lock().unwrap().get_mut(&scan_id).expect("scan ticket").force_expired = true;
        let report = doctor_check(&fix.home).await;
        assert_eq!(report["name"], "grok_leftovers");
        assert!(tickets().lock().unwrap().get(&scan_id).is_none());
        assert_eq!(std::fs::read_to_string(&note).unwrap(), "keep");
    }

    #[tokio::test]
    async fn purge_forgets_only_the_removed_cwd_ledger() {
        let fix = fix().await;
        let writer = agent_dir(&fix.home, "writer");
        let editor = agent_dir(&fix.home, "editor");
        let writer_cwd = crate::runtime::grok::session_files::encoded_cwd(&writer).unwrap();
        let editor_cwd = crate::runtime::grok::session_files::encoded_cwd(&editor).unwrap();
        let note = session_dir(&fix.user_home, &writer).join("note.txt");
        std::fs::write(&note, "gone").unwrap();
        let writer_id = uuid::Uuid::new_v4().to_string();
        let editor_id = uuid::Uuid::new_v4().to_string();
        {
            let store = crate::native_sessions::store::NativeSessionStore::open(&fix.home).unwrap();
            store.record_grok_spawn(&writer_id, &writer_cwd).unwrap();
            store.record_grok_spawn(&editor_id, &editor_cwd).unwrap();
        }
        let scan = payload(call(&fix, &fix.admin, "system.grok_leftovers.scan", json!({})).await);
        let purged = payload(call(&fix, &fix.admin, "system.grok_leftovers.purge", purge_body(scan["scan_id"].as_str().unwrap())).await);
        assert_eq!(purged["complete"], true);
        assert!(!note.exists());
        let rows = crate::native_sessions::store::NativeSessionStore::open(&fix.home).unwrap()
            .grok_spawned_sessions().unwrap();
        assert!(rows.iter().any(|row| row.uuid == writer_id && row.encoded_cwd == writer_cwd),
            "a ledger uuid whose directory was not removed stays");
        assert!(rows.iter().any(|row| row.uuid == editor_id && row.encoded_cwd == editor_cwd));
    }

    #[test]
    fn repeated_purge_refusals_collapse_per_actor() {
        let root = crate::fs_safe::gateway_test_home();
        let home = root.path().join(".duduclaw");
        std::fs::create_dir_all(&home).unwrap();
        let db = UserDb::new(&home.join("users.db")).unwrap();
        let user = db.create_user("audit@test.invalid", "Audit", "test-password-123", UserRole::Employee).unwrap();
        let start = Instant::now();
        audit_purge_refusal_at(&db, &home, &user.id, "role", start);
        audit_purge_refusal_at(&db, &home, &user.id, "role", start + std::time::Duration::from_secs(1));
        audit_purge_refusal_at(&db, &home, &user.id, "step_up", start + std::time::Duration::from_secs(2));
        let rows = db.query_audit_log(Some(&user.id), Some("grok_leftovers.purge_refused"), 10).unwrap();
        // The first refusal of each reason is written immediately.
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert!(rows.iter().any(|row| {
            let detail = row.detail.as_deref().unwrap_or("");
            detail.contains("role") && !detail.contains("suppressed")
        }), "{rows:?}");
        assert!(rows.iter().any(|row| row.detail.as_deref().unwrap_or("").contains("step_up")), "{rows:?}");
        flush_expired_refusal_windows(&db, &home, start + std::time::Duration::from_secs(30));
        assert_eq!(db.query_audit_log(Some(&user.id), Some("grok_leftovers.purge_refused"), 10).unwrap().len(), 2);
        audit_purge_refusal_at(&db, &home, &user.id, "role", start + std::time::Duration::from_secs(61));
        let rows = db.query_audit_log(Some(&user.id), Some("grok_leftovers.purge_refused"), 10).unwrap();
        assert_eq!(rows.len(), 4, "{rows:?}");
        let summary = rows.iter().filter_map(|row| row.detail.as_deref()).find(|d| d.contains("suppressed")).unwrap();
        assert!(summary.contains("\"count\":1") && summary.contains("role"), "{summary}");
        assert!(!summary.contains("step_up"), "{summary}");
        audit_purge_refusal_at(&db, &home, &user.id, "step_up", start + std::time::Duration::from_secs(62));
        assert_eq!(db.query_audit_log(Some(&user.id), Some("grok_leftovers.purge_refused"), 10).unwrap().len(), 5);
        flush_expired_refusal_windows(&db, &home, start + std::time::Duration::from_secs(122));
        let rows = db.query_audit_log(Some(&user.id), Some("grok_leftovers.purge_refused"), 10).unwrap();
        assert_eq!(rows.len(), 5, "{rows:?}");
        assert_eq!(rows.iter().filter(|row| row.detail.as_deref().unwrap_or("").contains("suppressed")).count(), 1);
    }

    #[tokio::test]
    async fn session_for_failure_is_audited() {
        let fix = fix().await;
        denied(fix.handler.handle_grok_leftovers("grok_leftovers.purge", purge_body("no-session"), &fix.admin).await);
        let rows = fix.db.query_audit_log(Some(&fix.admin.user_id), Some("grok_leftovers.session_for_failed"), 10).unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(rows[0].detail.as_deref().unwrap().contains("session"));
    }

    #[tokio::test]
    async fn purge_keeps_rows_it_did_not_remove_and_active_rows() {
        let fix = fix().await;
        let writer = agent_dir(&fix.home, "writer");
        let encoded = crate::runtime::grok::session_files::encoded_cwd(&writer).unwrap();
        let session = session_dir(&fix.user_home, &writer);
        let removed_id = uuid::Uuid::new_v4().to_string();
        let active_id = uuid::Uuid::new_v4().to_string();
        let kept_id = uuid::Uuid::new_v4().to_string();
        std::fs::create_dir_all(session.join(&removed_id)).unwrap();
        std::fs::write(session.join(&removed_id).join("note.txt"), "gone").unwrap();
        std::fs::create_dir_all(session.join(&active_id)).unwrap();
        std::fs::write(session.join(&active_id).join("live.txt"), "live").unwrap();
        crate::runtime::grok::session_files::test_mark_active(&active_id);
        struct ReleaseActive(String);
        impl Drop for ReleaseActive {
            fn drop(&mut self) {
                crate::runtime::grok::session_files::test_unmark_active(&self.0);
            }
        }
        let _release = ReleaseActive(active_id.clone());
        let outside = fix.user_home.join("outside-root");
        let outside_note = outside.join("sessions").join(&encoded).join(&kept_id).join("keep.txt");
        std::fs::create_dir_all(outside_note.parent().unwrap()).unwrap();
        std::fs::write(&outside_note, "keep").unwrap();
        let link = writer.join(".grok");
        link_other_root(&link, &outside);
        struct UnlinkRoot<'a>(&'a std::path::Path);
        impl Drop for UnlinkRoot<'_> {
            fn drop(&mut self) {
                #[cfg(unix)]
                { let _ = std::fs::remove_file(self.0); }
                #[cfg(windows)]
                { let _ = std::fs::remove_dir(self.0); }
            }
        }
        let _unlink = UnlinkRoot(&link);
        {
            let store = crate::native_sessions::store::NativeSessionStore::open(&fix.home).unwrap();
            store.record_grok_spawn(&removed_id, &encoded).unwrap();
            store.record_grok_spawn(&active_id, &encoded).unwrap();
            store.record_grok_spawn(&kept_id, &encoded).unwrap();
        }
        let scan = payload(call(&fix, &fix.admin, "system.grok_leftovers.scan", json!({})).await);
        assert_eq!(scan["links_refused"], true);
        let purged = payload(call(&fix, &fix.admin, "system.grok_leftovers.purge", purge_body(scan["scan_id"].as_str().unwrap())).await);
        assert_eq!(purged["complete"], true);
        let rows = crate::native_sessions::store::NativeSessionStore::open(&fix.home).unwrap()
            .grok_spawned_sessions().unwrap();
        assert!(rows.iter().all(|row| row.uuid != removed_id), "{rows:?}");
        assert!(rows.iter().any(|row| row.uuid == active_id && row.encoded_cwd == encoded), "{rows:?}");
        assert!(rows.iter().any(|row| row.uuid == kept_id && row.encoded_cwd == encoded), "{rows:?}");
        assert_eq!(std::fs::read_to_string(&outside_note).unwrap(), "keep");
        assert!(!session.join(&removed_id).exists());
        assert_eq!(std::fs::read_to_string(session.join(&active_id).join("live.txt")).unwrap(), "live");
    }

    #[tokio::test]
    async fn purge_skips_an_active_session_directory() {
        let fix = fix().await;
        let writer = agent_dir(&fix.home, "writer");
        let encoded = crate::runtime::grok::session_files::encoded_cwd(&writer).unwrap();
        let session = session_dir(&fix.user_home, &writer);
        let removed_id = uuid::Uuid::new_v4().to_string();
        let active_id = uuid::Uuid::new_v4().to_string();
        std::fs::create_dir_all(session.join(&removed_id)).unwrap();
        std::fs::write(session.join(&removed_id).join("note.txt"), "gone").unwrap();
        std::fs::create_dir_all(session.join(&active_id)).unwrap();
        std::fs::write(session.join(&active_id).join("live.txt"), "live").unwrap();
        crate::runtime::grok::session_files::test_mark_active(&active_id);
        struct ReleaseActive(String);
        impl Drop for ReleaseActive {
            fn drop(&mut self) {
                crate::runtime::grok::session_files::test_unmark_active(&self.0);
            }
        }
        let _release = ReleaseActive(active_id.clone());
        {
            let store = crate::native_sessions::store::NativeSessionStore::open(&fix.home).unwrap();
            store.record_grok_spawn(&removed_id, &encoded).unwrap();
            store.record_grok_spawn(&active_id, &encoded).unwrap();
        }
        let scan = payload(call(&fix, &fix.admin, "system.grok_leftovers.scan", json!({})).await);
        let scan_id = scan["scan_id"].as_str().unwrap();
        {
            let cache = tickets().lock().unwrap();
            let ticket = cache.get(scan_id).expect("scan ticket");
            let target = ticket.scan.targets.iter().find(|target| target.name == encoded).expect("writer target");
            assert!(target.manifest.iter().all(|line| !line.contains(active_id.as_str())), "{:?}", target.manifest);
            assert!(target.manifest.iter().any(|line| line.contains(removed_id.as_str())), "{:?}", target.manifest);
        }
        let purged = payload(call(&fix, &fix.admin, "system.grok_leftovers.purge", purge_body(scan_id)).await);
        assert_eq!(purged["complete"], true);
        assert!(!session.join(&removed_id).exists());
        assert_eq!(std::fs::read_to_string(session.join(&active_id).join("live.txt")).unwrap(), "live");
        let rows = crate::native_sessions::store::NativeSessionStore::open(&fix.home).unwrap()
            .grok_spawned_sessions().unwrap();
        assert!(rows.iter().all(|row| row.uuid != removed_id), "{rows:?}");
        assert!(rows.iter().any(|row| row.uuid == active_id && row.encoded_cwd == encoded), "{rows:?}");
    }

    fn link_other_root(link: &std::path::Path, target: &std::path::Path) {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).unwrap();
        }
        #[cfg(windows)]
        {
            let output = std::process::Command::new("cmd").args(["/d", "/c", "mklink", "/J"])
                .arg(link).arg(target).output().unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (link, target);
            panic!("this test needs a symlink or junction");
        }
    }

    const PASSWORD: &str = "test-password-123";

    fn password_proof_count(fix: &Fix) -> i64 {
        let raw = rusqlite::Connection::open(fix.home.join("users.db")).unwrap();
        raw.query_row("SELECT COUNT(*) FROM password_only_dashboard_proofs", [], |row| row.get(0)).unwrap()
    }

    #[tokio::test]
    async fn password_only_admin_purges_once_and_cannot_replay_the_proof() {
        let fix = password_fix().await;
        let writer = agent_dir(&fix.home, "writer");
        let note = session_dir(&fix.user_home, &writer).join("note.txt");
        std::fs::write(&note, "gone").unwrap();
        let scan = payload(call(&fix, &fix.admin, "system.grok_leftovers.scan", json!({})).await);
        assert_eq!(scan["totp_configured"], false);
        let scan_id = scan["scan_id"].as_str().unwrap();
        let step = payload(call(&fix, &fix.admin, "system.grok_leftovers.step_up", json!({"password": PASSWORD})).await);
        assert_eq!(step["verified"], true);
        assert_eq!(step["step_up"], "password");
        let csrf = step["step_up_csrf"].clone();
        assert!(fix.db.migration_confirmation_session(
            &fix.admin.user_id, SESSION, fix.admin.credential_epoch, chrono::Utc::now().timestamp(),
        ).unwrap().is_none(), "password proof must not satisfy the TOTP step-up reader");
        let purged = payload(call(
            &fix, &fix.admin, "system.grok_leftovers.purge",
            json!({"scan_id": scan_id, "step_up_csrf": csrf}),
        ).await);
        assert_eq!(purged["complete"], true);
        assert_eq!(purged["step_up"], "password");
        assert!(!note.exists());
        let detail = fix.db.query_audit_log(Some(&fix.admin.user_id), Some("grok_leftovers.purged"), 5)
            .unwrap().first().unwrap().detail.clone().unwrap();
        assert!(detail.contains("\"step_up\":\"password\""), "{detail}");
        assert!(!detail.contains("password+totp"), "{detail}");
        assert!(!detail.contains(PASSWORD), "{detail}");
        assert_eq!(password_proof_count(&fix), 0);

        let note_again = session_dir(&fix.user_home, &writer).join("again.txt");
        std::fs::write(&note_again, "keep").unwrap();
        let scan_again = payload(call(&fix, &fix.admin, "system.grok_leftovers.scan", json!({})).await);
        denied(call(
            &fix, &fix.admin, "system.grok_leftovers.purge",
            json!({"scan_id": scan_again["scan_id"], "step_up_csrf": csrf}),
        ).await);
        assert_eq!(std::fs::read_to_string(&note_again).unwrap(), "keep");
        let refused = refusal_details(&fix);
        assert!(refused.iter().any(|row| row.contains("step_up")), "{refused:?}");
    }

    #[tokio::test]
    async fn wrong_password_is_refused_and_audited() {
        let fix = password_fix().await;
        let writer = agent_dir(&fix.home, "writer");
        let note = session_dir(&fix.user_home, &writer).join("note.txt");
        std::fs::write(&note, "keep").unwrap();
        let _scan = payload(call(&fix, &fix.admin, "system.grok_leftovers.scan", json!({})).await);
        let wrong = "not-the-admin-password";
        denied(call(&fix, &fix.admin, "system.grok_leftovers.step_up", json!({"password": wrong})).await);
        let detail = fix.db.query_audit_log(Some(&fix.admin.user_id), Some("grok_leftovers.step_up_failed"), 10)
            .unwrap().first().unwrap().detail.clone().unwrap();
        assert!(detail.contains("wrong_password"), "{detail}");
        assert!(detail.contains("\"step_up\":\"password\""), "{detail}");
        assert!(!detail.contains(wrong), "{detail}");
        assert_eq!(std::fs::read_to_string(&note).unwrap(), "keep");
        assert_eq!(password_proof_count(&fix), 0);
        assert!(fix.db.query_audit_log(Some(&fix.admin.user_id), Some("grok_leftovers.purged"), 5).unwrap().is_empty());
    }

    fn error_text(frame: WsFrame) -> String {
        match frame {
            WsFrame::Response { ok: false, error: Some(error), .. } => error.as_str().map_or_else(|| error.to_string(), str::to_owned),
            other => panic!("expected an error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn password_step_up_spends_the_login_budget_with_one_message() {
        let fix = password_fix().await;
        let _scan = payload(call(&fix, &fix.admin, "system.grok_leftovers.scan", json!({})).await);
        let mut messages = std::collections::BTreeSet::new();
        for _ in 0..5 {
            messages.insert(error_text(call(&fix, &fix.admin, "system.grok_leftovers.step_up",
                json!({"password": "not-the-admin-password"})).await));
        }
        // The sixth attempt is throttled even with the right password, and
        // answers exactly like a wrong password.
        messages.insert(error_text(call(&fix, &fix.admin, "system.grok_leftovers.step_up",
            json!({"password": "test-password-123"})).await));
        assert_eq!(messages.into_iter().collect::<Vec<_>>(), [PASSWORD_STEP_UP_FAILED]);
        assert_eq!(password_proof_count(&fix), 0);
        let failed = fix.db.query_audit_log(Some(&fix.admin.user_id), Some("grok_leftovers.step_up_failed"), 20).unwrap();
        assert_eq!(failed.len(), 5, "throttled attempts are not audited: {failed:?}");
        assert!(!crate::server::check_login_rate_limit(
            std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED), &fix.admin.email));
    }

    #[tokio::test]
    async fn totp_admin_still_needs_the_password_and_totp_proof() {
        let fix = fix().await;
        let writer = agent_dir(&fix.home, "writer");
        let note = session_dir(&fix.user_home, &writer).join("note.txt");
        std::fs::write(&note, "keep").unwrap();
        let scan = payload(call(&fix, &fix.admin, "system.grok_leftovers.scan", json!({})).await);
        assert_eq!(scan["totp_configured"], true);
        let scan_id = scan["scan_id"].as_str().unwrap();
        denied(call(&fix, &fix.admin, "system.grok_leftovers.step_up", json!({"password": PASSWORD})).await);
        denied(call(&fix, &fix.admin, "system.grok_leftovers.step_up", json!({"password": "wrong-password"})).await);
        let rows = fix.db.query_audit_log(Some(&fix.admin.user_id), Some("grok_leftovers.step_up_failed"), 10).unwrap();
        assert!(rows.len() >= 2, "{rows:?}");
        for row in &rows {
            let detail = row.detail.as_deref().unwrap();
            assert!(detail.contains("totp_configured"), "{detail}");
            assert!(!detail.contains(PASSWORD) && !detail.contains("wrong-password"), "{detail}");
        }
        let forged = [9u8; 32];
        let raw = rusqlite::Connection::open(fix.home.join("users.db")).unwrap();
        raw.execute(
            "INSERT INTO password_only_dashboard_proofs(user_id,session_hash,epoch,verified_at,csrf) VALUES(?1,?2,?3,?4,?5)",
            rusqlite::params![
                fix.admin.user_id,
                format!("{:x}", sha2::Sha256::digest(SESSION.as_bytes())),
                fix.admin.credential_epoch,
                chrono::Utc::now().timestamp(),
                forged.as_slice(),
            ],
        ).unwrap();
        denied(call(
            &fix, &fix.admin, "system.grok_leftovers.purge",
            json!({"scan_id": scan_id, "step_up_csrf": forged.to_vec()}),
        ).await);
        assert_eq!(password_proof_count(&fix), 0);
        assert_eq!(std::fs::read_to_string(&note).unwrap(), "keep");
        let purged = payload(call(&fix, &fix.admin, "system.grok_leftovers.purge", purge_body(scan_id)).await);
        assert_eq!(purged["complete"], true);
        assert_eq!(purged["step_up"], "password+totp");
        assert!(!note.exists());
        let detail = fix.db.query_audit_log(Some(&fix.admin.user_id), Some("grok_leftovers.purged"), 5)
            .unwrap().first().unwrap().detail.clone().unwrap();
        assert!(detail.contains("password+totp"), "{detail}");
    }
}
