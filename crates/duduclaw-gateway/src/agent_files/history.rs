//! Version history of every profile file, kept OUTSIDE the employee's
//! directory: `<home>/agent_file_history/<agent>/<file>/<unix_ms>-<sha12>.<ext>`
//! plus an `index.jsonl` appended under the cross-process lock. Outside the
//! agent directory so the employee's CLI working directory, skill scans and
//! fork copies never see (or rewrite) it. Owner-only permissions.
//!
//! The first change of a file stores the content it replaced as an
//! `initial` version, so the very first edit can be undone too. The newest
//! `history_keep` versions are kept per file.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::FileKey;
use super::verdict::Verdict;

/// One index row (newest last on disk).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct VersionEntry {
    pub version_id: String,
    pub file: String,
    pub at: String,
    pub user_id: String,
    pub source: String,
    pub sha256: String,
    pub size: usize,
    /// Transactional writes are not visible/restorable until publication commits.
    #[serde(default)]
    pub provisional: bool,
    #[serde(default)]
    pub verdict: Option<String>,
    #[serde(default)]
    pub reason_categories: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_by: Option<String>,
}

/// Who and what produced a version.
#[derive(Debug, Clone, Default)]
pub(crate) struct VersionMeta {
    pub user_id: String,
    pub source: String,
    pub verdict: Option<Verdict>,
    pub reason_categories: Vec<String>,
    pub confirm_reason: Option<String>,
    pub approval_id: Option<String>,
    pub decided_by: Option<String>,
}

fn file_dir(home: &Path, agent_id: &str, key: &FileKey) -> PathBuf {
    home.join("agent_file_history").join(agent_id).join(key.history_dir())
}

fn ensure_private_dir(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create the version folder: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let root = dir.ancestors().find(|p| p.file_name().is_some_and(|n| n == "agent_file_history"));
        for p in dir.ancestors().take_while(|p| Some(*p) != root.and_then(Path::parent)) {
            let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700));
        }
    }
    Ok(())
}

/// A version id is `<unix_ms>-<12 hex>`; anything else is refused before it
/// can become a path.
pub(crate) fn is_valid_version_id(id: &str) -> bool {
    let Some((ms, sha)) = id.split_once('-') else { return false };
    !ms.is_empty()
        && ms.len() <= 20
        && ms.bytes().all(|b| b.is_ascii_digit())
        && sha.len() == 12
        && sha.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn read_index(dir: &Path) -> Vec<VersionEntry> {
    std::fs::read_to_string(dir.join("index.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<VersionEntry>(l).ok())
        .collect()
}

/// Store `content` as a new version. Returns its id.
pub(crate) fn record(
    home: &Path,
    agent_id: &str,
    key: &FileKey,
    content: &str,
    meta: &VersionMeta,
    keep: usize,
) -> Result<String, String> {
    record_inner(home, agent_id, key, content, meta, keep, false)
}

/// Persist rollback material without advertising an uncommitted version.
pub(crate) fn record_provisional(
    home: &Path, agent_id: &str, key: &FileKey, content: &str, meta: &VersionMeta,
) -> Result<String, String> {
    // A failed callback must not evict any previously committed version.
    record_inner(home, agent_id, key, content, meta, usize::MAX, true)
}

fn record_inner(
    home: &Path, agent_id: &str, key: &FileKey, content: &str, meta: &VersionMeta,
    keep: usize, provisional: bool,
) -> Result<String, String> {
    duduclaw_mcp_boundary::io_authority::verify_before_io().map_err(|e| e.to_string())?;
    let dir = file_dir(home, agent_id, key);
    ensure_private_dir(&dir)?;
    let sha = super::hash_of(content);
    let now = chrono::Utc::now();
    let mut stamp = now.timestamp_millis();
    let mut id = format!("{stamp}-{}", duduclaw_core::truncate_bytes(&sha, 12));
    // The profile lock serializes writers. Distinguish retries even within one ms.
    while dir.join(format!("{id}.{}", key.ext())).exists() {
        stamp += 1;
        id = format!("{stamp}-{}", duduclaw_core::truncate_bytes(&sha, 12));
    }
    let body = dir.join(format!("{id}.{}", key.ext()));
    if !body.exists() {
        crate::handlers::config_commit::write_owner_only(&body, content)
            .map_err(|e| format!("cannot store the version: {e}"))?;
    }
    let entry = VersionEntry {
        version_id: id.clone(),
        file: key.as_str().to_string(),
        at: now.to_rfc3339(),
        user_id: meta.user_id.clone(),
        source: meta.source.clone(),
        sha256: sha,
        size: content.len(),
        provisional,
        verdict: meta.verdict.map(|v| v.as_str().to_string()),
        reason_categories: meta.reason_categories.clone(),
        confirm_reason: meta.confirm_reason.clone(),
        approval_id: meta.approval_id.clone(),
        decided_by: meta.decided_by.clone(),
    };
    let index = dir.join("index.jsonl");
    let line = serde_json::to_string(&entry).map_err(|e| e.to_string())?;
    duduclaw_core::with_file_lock(&index, || {
        duduclaw_mcp_boundary::io_authority::verify_before_io()
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e.to_string()))?;
        let mut rows = read_index(&dir);
        rows.push(entry.clone());
        let keep = keep.max(1);
        let dropped: Vec<VersionEntry> = if rows.len() > keep { rows.drain(..rows.len() - keep).collect() } else { Vec::new() };
        if dropped.is_empty() {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&index)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&index, std::fs::Permissions::from_mode(0o600));
            }
            duduclaw_mcp_boundary::io_authority::verify_before_io()
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e.to_string()))?;
            return writeln!(f, "{line}");
        }
        let text: String = rows.iter().filter_map(|r| serde_json::to_string(r).ok()).map(|l| l + "\n").collect();
        crate::handlers::config_commit::replace_owner_only(&index, &text)?;
        for old in dropped {
            duduclaw_mcp_boundary::io_authority::verify_before_io()
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e.to_string()))?;
            if !rows.iter().any(|r| r.version_id == old.version_id) {
                let _ = std::fs::remove_file(dir.join(format!("{}.{}", old.version_id, key.ext())));
            }
        }
        Ok(())
    })
    .map_err(|e| format!("cannot update the version index: {e}"))?;
    Ok(id)
}

/// Finalize only after the external transaction has succeeded. A crash or
/// failure before this point leaves a hidden provisional record, never a false
/// claim that deletion committed. Caller still holds the profile lock.
pub(crate) fn finalize(
    home: &Path, agent_id: &str, key: &FileKey, version_id: &str, keep: usize,
) -> Result<(), String> {
    #[cfg(test)]
    if FAIL_FINALIZE.lock().unwrap().remove(&file_dir(home, agent_id, key)) {
        return Err("injected history finalize failure".into());
    }
    let dir = file_dir(home, agent_id, key);
    let index = dir.join("index.jsonl");
    duduclaw_core::with_file_lock(&index, || {
        duduclaw_mcp_boundary::io_authority::verify_before_io()
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e.to_string()))?;
        let mut rows = read_index(&dir);
        let entry = rows.iter_mut().find(|row| row.version_id == version_id)
            .ok_or_else(|| std::io::Error::other("provisional version missing"))?;
        entry.provisional = false;
        let keep = keep.max(1);
        let dropped: Vec<_> = if rows.len() > keep { rows.drain(..rows.len() - keep).collect() } else { Vec::new() };
        let text: String = rows.iter().map(|row| serde_json::to_string(row).map(|line| line + "\n"))
            .collect::<Result<Vec<_>, _>>().map_err(std::io::Error::other)?.concat();
        crate::handlers::config_commit::replace_owner_only(&index, &text)?;
        for old in dropped {
            if !rows.iter().any(|row| row.version_id == old.version_id) {
                let _ = std::fs::remove_file(dir.join(format!("{}.{}", old.version_id, key.ext())));
            }
        }
        Ok(())
    }).map_err(|e| format!("cannot finalize the version: {e}"))
}

#[cfg(test)]
static FAIL_FINALIZE: std::sync::Mutex<std::collections::BTreeSet<PathBuf>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

#[cfg(test)]
pub(crate) fn fail_next_finalize(home: &Path, agent_id: &str, key: &FileKey) {
    FAIL_FINALIZE.lock().unwrap().insert(file_dir(home, agent_id, key));
}

/// Caller holds the profile lock, so no publication is in flight. An abandoned
/// provisional entry is never evidence of a commit: discard it on the next
/// write or retirement, preserving all finalized versions and the live file.
pub(crate) fn discard_provisional(home: &Path, agent_id: &str, key: &FileKey) -> Result<(), String> {
    let dir = file_dir(home, agent_id, key);
    let index = dir.join("index.jsonl");
    if !dir.exists() { return Ok(()); }
    duduclaw_core::with_file_lock(&index, || {
        duduclaw_mcp_boundary::io_authority::verify_before_io()
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e.to_string()))?;
        let text = match std::fs::read_to_string(&index) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        let rows: Vec<VersionEntry> = text.lines().map(serde_json::from_str)
            .collect::<Result<_, _>>().map_err(std::io::Error::other)?;
        if !rows.iter().any(|row| row.provisional) { return Ok(()); }
        let kept = rows.iter().filter(|row| !row.provisional)
            .map(|row| serde_json::to_string(row).map(|line| line + "\n"))
            .collect::<Result<Vec<_>, _>>().map_err(std::io::Error::other)?.concat();
        crate::handlers::config_commit::replace_owner_only(&index, &kept)?;
        for row in rows.iter().filter(|row| row.provisional) {
            duduclaw_mcp_boundary::io_authority::verify_before_io()
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e.to_string()))?;
            if is_valid_version_id(&row.version_id) {
                let _ = std::fs::remove_file(dir.join(format!("{}.{}", row.version_id, key.ext())));
            }
        }
        Ok(())
    }).map_err(|e| format!("cannot reconcile provisional versions: {e}"))
}

/// Before the first recorded change, keep what the file contained as an
/// `initial` version (nothing when the file was empty or absent).
pub(crate) fn ensure_initial(home: &Path, agent_id: &str, key: &FileKey, before: &str, keep: usize) -> Result<(), String> {
    if before.is_empty() || !read_index(&file_dir(home, agent_id, key)).is_empty() {
        return Ok(());
    }
    let meta = VersionMeta { user_id: "system".into(), source: "initial".into(), ..Default::default() };
    record(home, agent_id, key, before, &meta, keep).map(|_| ())
}

/// Move an employee's whole history to `agent_file_history/_trash/<id>-<unix
/// ms>` (soft delete keeps the data, as the rest of the employee's folder is
/// kept; a new employee that later gets the same id starts with no history).
/// `Ok(None)` when there was nothing to move.
pub(crate) fn retire(home: &Path, agent_id: &str) -> Result<Option<PathBuf>, String> {
    let anchor = home.join("agents").join(agent_id).join("agent.toml");
    duduclaw_core::with_file_lock(&anchor, || {
        discard_provisional(home, agent_id, &FileKey::AgentToml).map_err(std::io::Error::other)?;
        retire_locked(home, agent_id).map_err(std::io::Error::other)
    }).map_err(|e| format!("cannot retire version history: {e}"))
}

/// Creation already holds the org lock and has not published its directory.
/// There is no live profile writer to lock; taking the normal profile lock
/// would create agents/<id> and make StagedAgentDir::publish reject the name.
pub(crate) fn retire_before_creation(
    org: &duduclaw_core::org_store::OrgMutationGuard, agent_id: &str,
) -> Result<Option<PathBuf>, String> {
    if !duduclaw_core::is_valid_agent_id(agent_id) {
        return Err("invalid agent id".into());
    }
    let home = org.home();
    match std::fs::symlink_metadata(home.join("agents").join(agent_id)) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
        Err(error) => return Err(format!("cannot inspect employee directory: {error}")),
        Ok(_) => return Err("employee directory already exists".into()),
    }
    discard_provisional(home, agent_id, &FileKey::AgentToml)?;
    retire_locked(home, agent_id)
}

fn retire_locked(home: &Path, agent_id: &str) -> Result<Option<PathBuf>, String> {
    let root = home.join("agent_file_history");
    let dir = root.join(agent_id);
    if !dir.is_dir() {
        return Ok(None);
    }
    let trash = root.join("_trash");
    ensure_private_dir(&trash)?;
    let dest = trash.join(format!("{agent_id}-{}", chrono::Utc::now().timestamp_millis()));
    std::fs::rename(&dir, &dest).map_err(|e| format!("cannot move the version history: {e}"))?;
    Ok(Some(dest))
}

/// Every kept version, newest first.
pub(crate) fn list(home: &Path, agent_id: &str, key: &FileKey) -> Vec<VersionEntry> {
    let mut rows: Vec<_> = read_index(&file_dir(home, agent_id, key)).into_iter().filter(|row| !row.provisional).collect();
    rows.reverse();
    rows
}

/// The newest version, if any.
pub(crate) fn last(home: &Path, agent_id: &str, key: &FileKey) -> Option<VersionEntry> {
    list(home, agent_id, key).into_iter().next()
}

/// The newest version whose content hashes to `sha256`.
pub(crate) fn find_by_sha(home: &Path, agent_id: &str, key: &FileKey, sha256: &str) -> Option<String> {
    list(home, agent_id, key).into_iter().find(|v| v.sha256 == sha256).map(|v| v.version_id)
}

/// The content of one kept version.
pub(crate) fn read_version(home: &Path, agent_id: &str, key: &FileKey, version_id: &str) -> Result<String, String> {
    if !is_valid_version_id(version_id) {
        return Err("invalid version id".into());
    }
    let dir = file_dir(home, agent_id, key);
    if !read_index(&dir).iter().any(|v| v.version_id == version_id && !v.provisional) {
        return Err("this version is no longer kept".into());
    }
    std::fs::read_to_string(dir.join(format!("{version_id}.{}", key.ext())))
        .map_err(|_| "this version is no longer kept".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(source: &str) -> VersionMeta {
        VersionMeta { user_id: "u1".into(), source: source.into(), ..Default::default() }
    }

    #[test]
    fn records_lists_reads_and_prunes() {
        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        ensure_initial(h, "a1", &FileKey::Soul, "", 5).unwrap();
        assert!(list(h, "a1", &FileKey::Soul).is_empty(), "nothing to keep for an empty file");
        ensure_initial(h, "a1", &FileKey::Soul, "v0", 5).unwrap();
        let mut ids = Vec::new();
        for i in 1..=6 {
            ids.push(record(h, "a1", &FileKey::Soul, &format!("v{i}"), &meta("dashboard"), 5).unwrap());
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        ensure_initial(h, "a1", &FileKey::Soul, "again", 5).unwrap();
        let rows = list(h, "a1", &FileKey::Soul);
        assert_eq!(rows.len(), 5, "keeps the newest five");
        assert_eq!(rows[0].version_id, ids[5]);
        assert!(rows.iter().all(|r| r.source == "dashboard"), "initial pruned, not re-added");
        assert_eq!(read_version(h, "a1", &FileKey::Soul, &ids[5]).unwrap(), "v6");
        assert!(read_version(h, "a1", &FileKey::Soul, &ids[0]).is_err(), "pruned");
        assert!(read_version(h, "a1", &FileKey::Soul, "../../etc").is_err());
        assert_eq!(find_by_sha(h, "a1", &FileKey::Soul, &super::super::hash_of("v4")), Some(ids[3].clone()));
        let dir = file_dir(h, "a1", &FileKey::Soul);
        let bodies = std::fs::read_dir(&dir)
            .unwrap()
            .filter(|e| e.as_ref().unwrap().path().extension().is_some_and(|x| x == "md"))
            .count();
        assert_eq!(bodies, 5, "pruned version files are deleted");
        assert!(!h.join("agents").exists(), "nothing inside the agent directory");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let body = dir.join(format!("{}.md", ids[5]));
            assert_eq!(std::fs::metadata(body).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        }
    }

    #[test]
    fn provisional_history_is_hidden_until_successful_publication() {
        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        let key = FileKey::AgentToml;
        let initial = record(h, "a1", &key, "active", &meta("initial"), 1).unwrap();
        let failed = record_provisional(h, "a1", &key, "deleted", &meta("self_create.delete")).unwrap();
        assert_eq!(list(h, "a1", &key).len(), 1);
        assert_eq!(last(h, "a1", &key).unwrap().version_id, initial);
        assert!(read_version(h, "a1", &key, &failed).is_err());
        assert!(find_by_sha(h, "a1", &key, &super::super::hash_of("deleted")).is_none());
        // A retry can stage the same bytes without finalizing the failed attempt.
        let retry = record_provisional(h, "a1", &key, "deleted", &meta("self_create.delete")).unwrap();
        assert_ne!(retry, failed);
        finalize(h, "a1", &key, &retry, 1).unwrap();
        assert_eq!(list(h, "a1", &key).len(), 1);
        assert_eq!(last(h, "a1", &key).unwrap().version_id, retry);
        assert_eq!(read_version(h, "a1", &key, &retry).unwrap(), "deleted");
        assert!(read_version(h, "a1", &key, &failed).is_err());
        assert!(read_version(h, "a1", &key, &initial).is_err());
    }

    #[test]
    fn retired_history_is_not_seen_by_a_new_employee_with_the_same_id() {
        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        record(h, "a1", &FileKey::Soul, "old employee", &meta("dashboard"), 5).unwrap();
        let moved = retire(h, "a1").unwrap().unwrap();
        assert!(moved.starts_with(h.join("agent_file_history/_trash")));
        assert!(list(h, "a1", &FileKey::Soul).is_empty());
        assert!(retire(h, "a1").unwrap().is_none());
    }

    #[test]
    fn creation_retires_history_without_publishing_an_employee_directory() {
        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        let org = duduclaw_core::org_store::lock_org_mutations(h).unwrap();
        assert!(retire_before_creation(&org, "a1").unwrap().is_none());
        assert!(!h.join("agents/a1").exists());
        let key = FileKey::AgentToml;
        let kept = record(h, "a1", &key, "active", &meta("initial"), 5).unwrap();
        let pending = record_provisional(h, "a1", &key, "deleted", &meta("self_create.delete")).unwrap();
        let moved = retire_before_creation(&org, "a1").unwrap().unwrap();
        assert!(moved.join(key.history_dir()).join(format!("{kept}.toml")).is_file());
        assert!(!moved.join(key.history_dir()).join(format!("{pending}.toml")).exists());
        assert!(!h.join("agents/a1").exists());
        assert!(retire_before_creation(&org, "a1").unwrap().is_none());
        std::fs::create_dir_all(h.join("agents/a1")).unwrap();
        record(h, "a1", &key, "replacement", &meta("initial"), 5).unwrap();
        assert!(retire_before_creation(&org, "a1").is_err());
        assert_eq!(list(h, "a1", &key).len(), 1);
    }

    #[test]
    fn version_ids_are_strict() {
        assert!(is_valid_version_id("1730000000000-0123456789ab"));
        for bad in ["", "1-0123", "x-0123456789ab", "1-0123456789AB", "1-0123456789ab/..", "-0123456789ab"] {
            assert!(!is_valid_version_id(bad), "{bad}");
        }
    }
}
