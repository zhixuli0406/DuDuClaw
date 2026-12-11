//! Grok plaintext retention, independent of native conversation resume.
//! Only ledgered UUIDs are removable. Never enumerate a user's session tree.
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use crate::fs_safe::{EntryKind, SafeDir};
use crate::native_sessions::store::NativeSessionStore;

fn active() -> &'static Mutex<HashSet<String>> {
    static ACTIVE: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    ACTIVE.get_or_init(|| Mutex::new(HashSet::new()))
}

/// A poisoned registry counts as active so purge will not delete a session
/// that might still be running.
pub(crate) fn is_active(id: &str) -> bool {
    match active().lock() {
        Ok(running) => running.contains(id),
        Err(_) => true,
    }
}

/// Grok 1.0.106's RFC 3986 URL-encoded cwd component. Long paths use an
/// undocumented slug/hash scheme; refuse before spawning rather than guess a
/// deletion target. P0/P10 must verify that scheme before enabling those paths.
pub(crate) fn encoded_cwd(cwd: &Path) -> Result<String, String> {
    if !cwd.is_absolute() { return Err("Grok working directory must be absolute".into()); }
    let cwd = cwd.to_str().ok_or("Grok working directory is not UTF-8")?;
    let mut encoded = String::new();
    for byte in cwd.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            use std::fmt::Write;
            write!(&mut encoded, "%{byte:02X}").expect("writing to String cannot fail");
        }
    }
    if encoded.len() > 255 { return Err("Grok working directory exceeds verified session-name limit".into()); }
    component(&encoded)?;
    Ok(encoded)
}

fn component(name: &str) -> Result<(), String> {
    if name.is_empty() || matches!(name, "." | "..") || name.len() > 255
        || name.chars().any(|c| c.is_control() || matches!(c, '/' | '\\' | ':')) {
        return Err("invalid Grok session path component".into());
    }
    Ok(())
}

fn validate_uuid(id: &str) -> Result<(), String> {
    let uuid = uuid::Uuid::parse_str(id).map_err(|_| "invalid Grok session UUID")?;
    if uuid.to_string() != id { return Err("noncanonical Grok session UUID".into()); }
    Ok(())
}

/// Always supplied, even when native_resume is disabled. Grok's child agents
/// allocate their own unledgered sessions, so they must also stay disabled.
pub(super) fn privacy_args(id: &str) -> Result<Vec<String>, String> {
    validate_uuid(id)?;
    Ok(vec!["-s".into(), id.into(), "--no-memory".into(), "--no-subagents".into()])
}

/// Resolve relative GROK_HOME against the exact cwd used for both spawns.
pub(crate) fn grok_home(user_home: &Path, override_home: Option<&str>, cwd: &Path) -> PathBuf {
    let root = override_home.map(str::trim).filter(|s| !s.is_empty())
        .map(PathBuf::from).unwrap_or_else(|| user_home.join(".grok"));
    if root.is_absolute() { root } else { cwd.join(root) }
}

fn fs_error(error: io::Error) -> String {
    format!("Grok session filesystem operation failed: {error}")
}

fn open_optional(path: &Path) -> Result<Option<SafeDir>, String> {
    match SafeDir::open_nofollow(path, false) {
        Ok(dir) => Ok(Some(dir)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(fs_error(error)),
    }
}

fn session_parent(root: &Path, cwd: &str) -> Result<Option<SafeDir>, String> {
    component(cwd)?;
    let Some(root) = open_optional(root)? else { return Ok(None); };
    let Some(sessions) = root.child_dir("sessions", false).map_err(fs_error)? else { return Ok(None); };
    sessions.child_dir(cwd, false).map_err(fs_error)
}

/// Reject every symlink/reparse point, including ancestors and nested entries.
/// Every traversal/deletion is relative to pinned handles, never a checked path
/// reopened by remove_dir_all. No files are read, truncated or rewritten.
pub(crate) fn remove_tree(parent: &SafeDir, name: &str, depth: usize) -> Result<(), String> {
    if depth > 64 { return Err("Grok session directory nested too deeply".into()); }
    let Some(dir) = parent.child_dir(name, false).map_err(fs_error)? else { return Ok(()); };
    for entry in dir.list().map_err(fs_error)? {
        match entry.kind {
            EntryKind::Dir => remove_tree(&dir, &entry.name, depth + 1)?,
            EntryKind::File => dir.remove_file(&entry.name).map_err(fs_error)?,
            EntryKind::Other => return Err("Grok session cleanup refuses links or special files".into()),
        }
    }
    // Windows directory handles deny delete sharing. Release the child before
    // opening it with DELETE access; that open independently refuses reparses.
    drop(dir);
    parent.remove_empty_dir(name).map_err(fs_error)
}

fn delete_session(root: &Path, cwd: &str, id: &str) -> Result<bool, String> {
    validate_uuid(id)?;
    let Some(parent) = session_parent(root, cwd)? else { return Ok(false); };
    match parent.entry(id).map_err(fs_error)? {
        None => Ok(false),
        Some(entry) if entry.kind == EntryKind::Dir => {
            remove_tree(&parent, id, 0)?;
            Ok(true)
        }
        Some(_) => Err("Grok session cleanup refuses a non-directory UUID entry".into()),
    }
}

fn sweep_locked(store: &NativeSessionStore, root: &Path, running: &HashSet<String>) -> Result<usize, String> {
    let mut removed = 0;
    for row in store.grok_spawned_sessions()? {
        if running.contains(&row.uuid) { continue; }
        match delete_session(root, &row.encoded_cwd, &row.uuid) {
            Ok(true) => {
                store.forget_grok_spawn(&row.uuid, &row.encoded_cwd)?;
                removed += 1;
            }
            // The operator may have changed GROK_HOME. An absent entry here
            // cannot prove that its original root was cleaned; retain the row.
            Ok(false) => {},
            Err(_) => tracing::warn!(count = 1, "Grok session sweep retained a ledger entry"),
        }
    }
    Ok(removed)
}

/// May also be called by the P7 startup/hourly retention job. Opening the store
/// requires the gateway lock; the active registry serializes sweeps with calls.
pub(crate) fn sweep(home: &Path, root: &Path) -> Result<usize, String> {
    let running = active().lock().map_err(|_| "Grok session registry unavailable")?;
    let store = NativeSessionStore::open(home)?;
    sweep_locked(&store, root, &running)
}

/// Forget ledger rows only for session directories this purge actually removed.
/// Does not touch the filesystem. An active UUID keeps its row. A UUID whose
/// directory was not in `removed` stays too: absence cannot prove another root
/// was cleaned (same rule as the sweep above).
pub(crate) fn forget_removed_grok_spawns(home: &Path, encoded_cwd: &str, removed: &[String]) -> Result<(), String> {
    component(encoded_cwd)?;
    let running = active().lock().map_err(|_| "Grok session registry unavailable")?;
    let store = NativeSessionStore::open(home)?;
    for name in removed {
        if validate_uuid(name).is_err() || running.contains(name) {
            continue;
        }
        store.forget_grok_spawn(name, encoded_cwd)?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn test_mark_active(id: &str) {
    active().lock().expect("Grok session registry").insert(id.to_owned());
}

#[cfg(test)]
pub(crate) fn test_unmark_active(id: &str) {
    if let Ok(mut running) = active().lock() {
        running.remove(id);
    }
}

pub(super) struct SessionGuard {
    home: PathBuf,
    root: PathBuf,
    cwd: String,
    id: String,
    finished: bool,
}

impl SessionGuard {
    pub(super) fn path(&self) -> PathBuf {
        self.root.join("sessions").join(&self.cwd).join(&self.id)
    }

    /// Create only our ledgered UUID under the fresh private call home.
    pub(super) fn create_directory(&self) -> Result<PathBuf, String> {
        let root = SafeDir::open_nofollow(&self.root, false).map_err(fs_error)?;
        let sessions = root.child_dir("sessions", true).map_err(fs_error)?.ok_or("missing sessions directory")?;
        let cwd = sessions.child_dir(&self.cwd, true).map_err(fs_error)?.ok_or("missing cwd directory")?;
        cwd.child_dir(&self.id, true).map_err(fs_error)?.ok_or("missing UUID directory")?;
        Ok(self.root.join("sessions").join(&self.cwd).join(&self.id))
    }

    /// Must succeed before handing any prompt to Grok. Neither a disabled
    /// native_resume nor an unreadable ledger may bypass retention controls.
    pub(super) fn begin(home: &Path, root: &Path, cwd: &Path, id: &str) -> Result<Self, String> {
        validate_uuid(id)?;
        let cwd = encoded_cwd(cwd)?;
        let mut running = active().lock().map_err(|_| "Grok session registry unavailable")?;
        let store = NativeSessionStore::open(home)?;
        sweep_locked(&store, root, &running)?;
        if running.contains(id) || store.grok_spawned_sessions()?.iter().any(|row| row.uuid == id) {
            return Err("Grok session UUID already ledgered".into());
        }
        if let Some(parent) = session_parent(root, &cwd)? {
            if parent.entry(id).map_err(fs_error)?.is_some() {
                return Err("Grok session UUID already exists".into());
            }
        }
        store.record_grok_spawn(id, &cwd)?;
        running.insert(id.to_owned());
        Ok(Self { home: home.to_owned(), root: root.to_owned(), cwd, id: id.to_owned(), finished: false })
    }

    /// Used before a PTY retry: -s opens a NEW session, so the first attempt's
    /// directory must be removed before retrying the same UUID. Keep the row
    /// and active registration across both attempts.
    pub(super) fn prepare_retry(&self) -> Result<(), String> {
        let _store = NativeSessionStore::open(&self.home)?;
        delete_session(&self.root, &self.cwd, &self.id)?;
        Ok(())
    }

    fn cleanup(&self, forget: bool) -> Result<(), String> {
        let store = NativeSessionStore::open(&self.home)?;
        delete_session(&self.root, &self.cwd, &self.id)?;
        if forget { store.forget_grok_spawn(&self.id, &self.cwd)?; }
        Ok(())
    }

    pub(super) fn finish(mut self) {
        self.finished = true;
        if let Err(error) = self.cleanup(true) {
            tracing::warn!(%error, "Grok session cleanup deferred to ledger sweep");
        }
    }
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        if !self.finished {
            // Cancellation drops the process-tree guard first, but reaping can
            // finish asynchronously. Keep the row even after deleting so a
            // late writer is caught by a later sweep.
            if let Err(error) = self.cleanup(false) {
                tracing::warn!(%error, "Grok cancelled session retained for sweep");
            }
        }
        if let Ok(mut running) = active().lock() { running.remove(&self.id); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> crate::fs_safe::GatewayTestHome {
        let home = crate::fs_safe::gateway_test_home();
        duduclaw_core::gateway_instance::acquire(home.path()).unwrap();
        home
    }

    fn session(root: &Path, cwd: &str, id: &str) -> PathBuf {
        let path = root.join("sessions").join(cwd).join(id);
        std::fs::create_dir_all(path.join("nested")).unwrap();
        std::fs::write(path.join("nested/transcript"), "private transcript").unwrap();
        path
    }

    #[test]
    fn grok_deletes_only_own_session_dir() {
        let home = home();
        let root = home.path().join("grok");
        let cwd = encoded_cwd(home.path()).unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let guard = SessionGuard::begin(home.path(), &root, home.path(), &id).unwrap();
        let own = session(&root, &cwd, &id);
        let user = session(&root, &cwd, &uuid::Uuid::new_v4().to_string());
        let similar_name = session(&root, &cwd, &format!("{id}-user"));
        let other_cwd = session(&root, "other-workspace", &id);
        std::fs::create_dir_all(root.join("memory-v2")).unwrap();
        std::fs::write(root.join("memory-v2/user"), "personal memory").unwrap();
        guard.finish();
        assert!(!own.exists());
        assert!(user.join("nested/transcript").exists());
        assert!(similar_name.join("nested/transcript").exists());
        assert!(other_cwd.join("nested/transcript").exists());
        assert_eq!(std::fs::read_to_string(root.join("memory-v2/user")).unwrap(), "personal memory");
        assert!(NativeSessionStore::open(home.path()).unwrap().grok_spawned_sessions().unwrap().is_empty());
    }

    #[test]
    fn grok_sweep_ignores_unledgered_dirs() {
        let home = home();
        let root = home.path().join("grok");
        let cwd = encoded_cwd(home.path()).unwrap();
        let store = NativeSessionStore::open(home.path()).unwrap();
        let stale_id = uuid::Uuid::new_v4().to_string();
        store.record_grok_spawn(&stale_id, &cwd).unwrap();
        let stale = session(&root, &cwd, &stale_id);
        let user = session(&root, &cwd, &uuid::Uuid::new_v4().to_string());
        let active_id = uuid::Uuid::new_v4().to_string();
        let guard = SessionGuard::begin(home.path(), &root, home.path(), &active_id).unwrap();
        let live = session(&root, &cwd, &active_id);
        assert!(!stale.exists(), "begin sweeps previous calls");
        assert_eq!(sweep(home.path(), &root).unwrap(), 0);
        assert!(user.exists());
        assert!(live.exists());
        guard.finish();
    }

    #[cfg(unix)]
    #[test]
    fn grok_delete_refuses_symlink() {
        use std::os::unix::fs::symlink;
        let home = home();
        let root = home.path().join("grok");
        let cwd = encoded_cwd(home.path()).unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let store = NativeSessionStore::open(home.path()).unwrap();
        store.record_grok_spawn(&id, &cwd).unwrap();
        let target = home.path().join("user-data");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("keep"), "user data").unwrap();
        let parent = root.join("sessions").join(&cwd);
        std::fs::create_dir_all(&parent).unwrap();
        symlink(&target, parent.join(&id)).unwrap();
        assert!(delete_session(&root, &cwd, &id).is_err());
        assert_eq!(sweep(home.path(), &root).unwrap(), 0);
        assert_eq!(store.grok_spawned_sessions().unwrap().len(), 1);
        std::fs::remove_file(parent.join(&id)).unwrap();
        std::fs::create_dir(parent.join(&id)).unwrap();
        symlink(&target, parent.join(&id).join("nested")).unwrap();
        assert!(delete_session(&root, &cwd, &id).is_err());
        let alias = home.path().join("alias");
        symlink(&root, &alias).unwrap();
        assert!(delete_session(&alias, &cwd, &id).is_err());
        assert_eq!(std::fs::read_to_string(target.join("keep")).unwrap(), "user data");
    }

    #[test]
    fn grok_pty_retry_reuses_same_uuid() {
        let home = home();
        let root = home.path().join("grok");
        let cwd = encoded_cwd(home.path()).unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let guard = SessionGuard::begin(home.path(), &root, home.path(), &id).unwrap();
        let args = privacy_args(&id).unwrap();
        let first = session(&root, &cwd, &id);
        guard.prepare_retry().unwrap();
        assert!(!first.exists(), "-s refuses an already existing session");
        assert_eq!(args, privacy_args(&id).unwrap());
        let rows = NativeSessionStore::open(home.path()).unwrap().grok_spawned_sessions().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].uuid, id);
        let retry = session(&root, &cwd, &id);
        assert_eq!(sweep(home.path(), &root).unwrap(), 0);
        guard.finish();
        assert!(!retry.exists());
    }

    #[test]
    fn grok_cancel_keeps_ledger_for_late_writers() {
        let home = home();
        let root = home.path().join("grok");
        let cwd = encoded_cwd(home.path()).unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let guard = SessionGuard::begin(home.path(), &root, home.path(), &id).unwrap();
        let path = session(&root, &cwd, &id);
        drop(guard);
        assert!(!path.exists());
        session(&root, &cwd, &id);
        assert_eq!(sweep(home.path(), &root).unwrap(), 1);
        assert!(!path.exists());
    }

    #[test]
    fn grok_cleanup_requires_gateway_lock_and_safe_components() {
        let home = tempfile::tempdir().unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        assert!(SessionGuard::begin(home.path(), home.path(), home.path(), &id).is_err());
        assert!(sweep(home.path(), home.path()).is_err());
        assert!(delete_session(home.path(), "../outside", &id).is_err());
        assert!(delete_session(home.path(), "safe", "../outside").is_err());
    }

    #[test]
    fn grok_begin_refuses_existing_uuid_without_deleting_it() {
        let home = home();
        let root = home.path().join("grok");
        let cwd = encoded_cwd(home.path()).unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let user = session(&root, &cwd, &id);
        assert!(SessionGuard::begin(home.path(), &root, home.path(), &id).is_err());
        assert_eq!(std::fs::read_to_string(user.join("nested/transcript")).unwrap(), "private transcript");
        assert!(NativeSessionStore::open(home.path()).unwrap().grok_spawned_sessions().unwrap().is_empty());
    }

    #[test]
    fn grok_sweep_keeps_missing_rows_when_home_changes() {
        let home = home();
        let root = home.path().join("grok");
        let cwd = encoded_cwd(home.path()).unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let store = NativeSessionStore::open(home.path()).unwrap();
        store.record_grok_spawn(&id, &cwd).unwrap();
        let stale = session(&root, &cwd, &id);
        assert_eq!(sweep(home.path(), &home.path().join("other-grok")).unwrap(), 0);
        assert!(stale.exists());
        assert_eq!(store.grok_spawned_sessions().unwrap().len(), 1);
        assert_eq!(sweep(home.path(), &root).unwrap(), 1);
        assert!(!stale.exists());
    }

    #[cfg(unix)]
    #[test]
    fn grok_cleanup_failure_retains_ledger_for_sweep() {
        use std::os::unix::fs::symlink;
        let home = home();
        let root = home.path().join("grok");
        let cwd = encoded_cwd(home.path()).unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let guard = SessionGuard::begin(home.path(), &root, home.path(), &id).unwrap();
        let own = session(&root, &cwd, &id);
        let user = home.path().join("personal-memory");
        std::fs::write(&user, "keep").unwrap();
        symlink(&user, own.join("link")).unwrap();
        assert!(guard.prepare_retry().is_err(), "unsafe cleanup must stop the retry");
        guard.finish();
        let store = NativeSessionStore::open(home.path()).unwrap();
        assert_eq!(store.grok_spawned_sessions().unwrap().len(), 1);
        assert_eq!(std::fs::read_to_string(&user).unwrap(), "keep");
        std::fs::remove_file(own.join("link")).unwrap();
        assert_eq!(sweep(home.path(), &root).unwrap(), 1);
        assert!(!own.exists());
        assert!(store.grok_spawned_sessions().unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn grok_cwd_encoding_and_home_override() {
        assert_eq!(encoded_cwd(Path::new("/tmp/員工 a_%~")).unwrap(), "%2Ftmp%2F%E5%93%A1%E5%B7%A5%20a_%25~");
        assert!(encoded_cwd(Path::new(&format!("/{}", "a".repeat(255)))).is_err());
        assert_eq!(grok_home(Path::new("/user"), Some("custom"), Path::new("/cwd")), Path::new("/cwd/custom"));
        assert_eq!(grok_home(Path::new("/user"), Some(" "), Path::new("/cwd")), Path::new("/user/.grok"));
    }
}
