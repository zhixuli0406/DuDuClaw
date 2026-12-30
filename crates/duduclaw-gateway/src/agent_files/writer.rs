//! The single writer for every human change to a profile file.
//!
//! Inside one cross-process lock on the file: re-read, compare the caller's
//! `base_hash` (optimistic concurrency), re-check the caller's permission
//! (the AI review may have taken seconds, and a binding can be revoked in
//! between), render the new text from the bytes just read, validate the
//! artifact that will take effect, keep the version, replace the file
//! owner-only and atomically, and update the SOUL / IDENTITY / USER / INSTRUCTIONS baseline.
//! After the lock: audit, registry rescan, channel notice, config event.

use std::path::Path;
use std::sync::Arc;

use duduclaw_agent::registry::AgentRegistry;
use duduclaw_security::audit::Severity;
use duduclaw_security::soul_guard;
use serde_json::json;
use tokio::sync::RwLock;
use tracing::warn;

use super::history::{self, VersionMeta};
use super::verdict::Verdict;
use super::{AgentFilesConfig, FileKey};

/// What happens to the stored SOUL / IDENTITY / USER / INSTRUCTIONS baseline after the write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Baseline {
    /// The person reviewed the whole content: it becomes the baseline.
    Accept,
    /// An automatic edit (rename sync): the baseline follows only when the
    /// content before the write was the approved one, so drift stays drift.
    AcceptIfWasIntact,
    /// The person checked the file exactly as it is now (it had been changed
    /// outside the dashboard) and accepts it: nothing is rewritten, but the
    /// content is kept as a version and becomes the baseline.
    AcceptCurrent,
}

/// Both texts approved by an admin-AI card: preview and raw commit base.
#[derive(Debug, Clone)]
pub(crate) struct AdminAiSnapshot {
    pub effective_hash: String,
    pub raw_hash: String,
}

/// Who and why, for the version index and the audit row.
#[derive(Debug, Clone)]
pub(crate) struct CommitMeta {
    pub user_id: String,
    pub source: &'static str,
    pub verdict: Option<Verdict>,
    pub basis: Option<&'static str>,
    pub reason_categories: Vec<String>,
    pub confirm_reason: Option<String>,
    pub approval_id: Option<String>,
    pub decided_by: Option<String>,
    pub severity: Severity,
    pub admin_ai_snapshot: Option<AdminAiSnapshot>,
}

impl CommitMeta {
    pub(crate) fn new(user_id: &str, source: &'static str) -> Self {
        Self {
            user_id: user_id.to_string(),
            source,
            verdict: None,
            basis: None,
            reason_categories: Vec::new(),
            confirm_reason: None,
            approval_id: None,
            decided_by: None,
            severity: Severity::Info,
            admin_ai_snapshot: None,
        }
    }
}

/// One write.
pub(crate) struct Commit<'a> {
    pub home: &'a Path,
    pub agent_id: &'a str,
    pub key: FileKey,
    /// `Some` = the caller's `base_hash`; `None` = render from whatever is
    /// current (internal edits whose mutation runs under the lock).
    pub expected_hash: Option<&'a str>,
    pub meta: CommitMeta,
    pub baseline: Baseline,
}

/// What a write did.
#[derive(Debug, Clone)]
pub(crate) struct Outcome {
    pub before: String,
    pub after: String,
    pub before_hash: String,
    pub hash: String,
    pub version_id: Option<String>,
    pub unchanged: bool,
    pub registry_reloaded: bool,
    /// Publication succeeded; history maintenance must not undo caller cleanup.
    pub history_warning: Option<String>,
}

/// Why a write did not happen.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum CommitError {
    /// The file changed since the caller read it.
    Conflict { current_hash: String },
    /// Refused: no permission (any more), invalid content, product policy.
    Refused(String),
    /// IO and other failures.
    Failed(String),
}

impl CommitError {
    pub(crate) fn message(&self) -> String {
        match self {
            Self::Conflict { .. } => "這個檔案在你編輯期間被其他人修改了，請重新載入後再試".into(),
            Self::Refused(m) | Self::Failed(m) => m.clone(),
        }
    }
}

enum Locked {
    Done(Outcome),
    Err(CommitError),
}

/// The locked section (synchronous; see the module doc).
pub(crate) fn commit_locked(
    c: &Commit<'_>,
    render: impl FnOnce(&str) -> Result<String, String>,
    guard: impl FnOnce() -> Result<(), String>,
) -> Result<Outcome, CommitError> {
    commit_locked_with_lifecycle(c, render, guard, false)
}

/// A stop request can require a barrier even if its status was already set.
pub(crate) fn commit_locked_with_lifecycle(
    c: &Commit<'_>,
    render: impl FnOnce(&str) -> Result<String, String>,
    guard: impl FnOnce() -> Result<(), String>,
    force_lifecycle_barrier: bool,
) -> Result<Outcome, CommitError> {
    commit_locked_inner(c, render, guard, force_lifecycle_barrier, None, None, None)
}

/// [`commit_locked_with_lifecycle`] with an optional hard bound on the
/// advisory file-lock wait (`Some(d)`: give up after `d` with a
/// [`LOCK_WAIT_TIMEOUT`] error, nothing written). RM-027 round 6: for an
/// out-of-process writer (the CLI's MCP `agent_update`) that holds the
/// global org lock.
pub(crate) fn commit_locked_with_lifecycle_within(
    c: &Commit<'_>,
    render: impl FnOnce(&str) -> Result<String, String>,
    guard: impl FnOnce() -> Result<(), String>,
    force_lifecycle_barrier: bool,
    lock_wait: Option<std::time::Duration>,
) -> Result<Outcome, CommitError> {
    commit_locked_inner(c, render, guard, force_lifecycle_barrier, lock_wait, None, None)
}

type TransactionalPublication<'a> = Box<dyn FnOnce(&Path, &str, &str) -> Result<(), String> + 'a>;

/// RM-216: keep the profile lock and lifecycle barrier across the users.db
/// transaction and exact-byte compensation. All ordinary validation/history
/// rules still run before the callback; metadata cannot opt into this path.
pub(crate) fn commit_locked_transactional(
    c: &Commit<'_>, render: impl FnOnce(&str) -> Result<String, String>,
    publish: impl FnOnce(&Path, &str, &str) -> Result<(), String>,
    wait: std::time::Duration,
) -> Result<Outcome, CommitError> {
    if c.key != FileKey::AgentToml {
        return Err(CommitError::Refused("transactional publication requires agent.toml".into()));
    }
    commit_locked_inner(c, render, || Ok(()), true, Some(wait), None, Some(Box::new(publish)))
}

/// Marker carried by every [`CommitError::Failed`] that means "the file lock
/// was not acquired within the caller's bound — nothing was written".
pub(crate) const LOCK_WAIT_TIMEOUT: &str = "lock_wait_timeout";

/// Does `message` (a [`CommitError::message`]) report a bounded lock wait
/// that ran out (nothing written)?
pub(crate) fn is_lock_wait_timeout(message: &str) -> bool {
    message.contains(LOCK_WAIT_TIMEOUT)
}

fn lock_timeout_error(c: &Commit<'_>, wait: std::time::Duration) -> CommitError {
    CommitError::Failed(format!(
        "{} 正被其他寫入佔用，等待 {} 秒後仍無法取得寫入鎖（{LOCK_WAIT_TIMEOUT}），沒有寫入",
        c.key.file_name(),
        wait.as_secs_f32()
    ))
}

/// The locked section. `lock_wait`: `None` = wait for the file lock as long
/// as it takes; `Some(d)` = give up after `d` (RM-027 round 5 — for a caller
/// that holds the global org lock and must never wait unboundedly).
fn commit_locked_inner(
    c: &Commit<'_>,
    render: impl FnOnce(&str) -> Result<String, String>,
    guard: impl FnOnce() -> Result<(), String>,
    force_lifecycle_barrier: bool,
    lock_wait: Option<std::time::Duration>,
    odoo_access_guard: Option<OdooAccessGuard<'_>>,
    transactional_publication: Option<TransactionalPublication<'_>>,
) -> Result<Outcome, CommitError> {
    let path = super::file_path(c.home, c.agent_id, &c.key).map_err(CommitError::Refused)?;
    let _authority = if path.file_name().and_then(|n| n.to_str()) == Some("agent.toml") {
        Some(duduclaw_core::authority_coordinator::AuthorityCoordinator::new(c.home)
            .write().map_err(|e| CommitError::Failed(e.to_string()))?)
    } else { None };
    let keep = AgentFilesConfig::load(c.home).history_keep;
    let anchor = lock_anchor(c, &path);
    let locked_section = || -> std::io::Result<Locked> {
        duduclaw_mcp_boundary::io_authority::verify_before_io()
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e.to_string()))?;
        // A skill is never created here, and its folder is writable by the
        // employee: bind it again under the lock (same existing regular
        // file, same folders) and check that binding once more right before
        // the replace.
        let bound = match skill_binding(c) {
            Ok(b) if b.as_ref().is_none_or(|b| b.path() == path) => b,
            Ok(_) => return Ok(Locked::Err(CommitError::Refused("skill file not found".into()))),
            Err(e) => return Ok(Locked::Err(CommitError::Refused(e))),
        };
        let (current, existed) = match std::fs::read_to_string(&path) {
            Ok(s) => (s, true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !c.key.is_skill() => (String::new(), false),
            Err(e) => return Ok(Locked::Err(CommitError::Failed(format!("cannot read {}: {e}", c.key.file_name())))),
        };
        let before_hash = super::hash_of(&current);
        if c.key == FileKey::AgentToml && c.meta.source == "admin_ai" {
            let Some(snapshot) = &c.meta.admin_ai_snapshot else {
                return Ok(Locked::Err(CommitError::Refused(crate::admin_ai::proposal::STALE.into())));
            };
            // Compare the bytes actually used by render, not a second raw-file
            // read: preset materialization can still describe the old base.
            if snapshot.raw_hash != before_hash {
                return Ok(Locked::Err(CommitError::Refused(crate::admin_ai::proposal::STALE.into())));
            }
            let effective_hash = match crate::admin_ai::route::effective_text(&c.home.join("agents").join(c.agent_id)) {
                Ok(text) => super::hash_of(&text),
                Err(_) => return Ok(Locked::Err(CommitError::Refused(crate::admin_ai::proposal::STALE.into()))),
            };
            if snapshot.effective_hash != effective_hash {
                return Ok(Locked::Err(CommitError::Refused(crate::admin_ai::proposal::STALE.into())));
            }
        }
        if let Some(expected) = c.expected_hash {
            if expected != before_hash {
                return Ok(Locked::Err(CommitError::Conflict { current_hash: before_hash }));
            }
        }
        let new = match render(&current) {
            Ok(n) => n,
            Err(e) => return Ok(Locked::Err(CommitError::Refused(e))),
        };
        if c.key == FileKey::AgentToml {
            let validation = new.parse::<toml::Table>().map_err(|e| e.to_string())
                .and_then(|table| crate::native_sessions::config::validate_agent(&table));
            if let Err(error) = validation {
                return Ok(Locked::Err(CommitError::Refused(error)));
            }
            // Only the dedicated adapter supplies this callback. Never infer
            // consent from caller-controlled metadata such as `source`.
            let checked = if odoo_access_guard.is_some() {
                require_only_odoo_agent_access_edit(&current, &new)
            } else {
                crate::handlers::config_commit::refuse_odoo_agent_widening_text_edit(&current, &new)
            };
            if let Err(e) = checked {
                return Ok(Locked::Err(CommitError::Refused(e)));
            }
        }
        let new = if c.key == FileKey::User {
            if new.len() > c.key.max_bytes() || new.chars().count() > super::MAX_USER_CHARS {
                return Ok(Locked::Err(CommitError::Refused("服務對象介紹超過大小限制".into())));
            }
            match duduclaw_security::credential_detect::mask_document(&new) {
                Ok(masked) => masked,
                Err(_) => return Ok(Locked::Err(CommitError::Refused("憑證掃描失敗，未寫入 USER.md".into()))),
            }
        } else { new };
        // Compare fresh bytes under the file lock, before any history or write.
        // The lease also covers external MCP edits and raw profile restoration.
        let _lifecycle = if c.key == FileKey::AgentToml
            && (force_lifecycle_barrier
                || duduclaw_core::autonomy_gate::lifecycle_barrier_required(&current, &new))
        {
            Some(duduclaw_core::autonomy_gate::exclusive_barrier(c.home)?)
        } else {
            None
        };
        duduclaw_mcp_boundary::io_authority::verify_before_io()
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e.to_string()))?;
        // Recheck authority after a potentially long admission drain.
        if let Err(e) = guard() {
            return Ok(Locked::Err(CommitError::Refused(e)));
        }
        let hash = super::hash_of(&new);
        let accept_current = new == current && c.baseline == Baseline::AcceptCurrent && c.key.protected_doc().is_some();
        if existed && new == current && !accept_current && transactional_publication.is_none() {
            return Ok(Locked::Done(Outcome {
                before: current,
                after: new,
                before_hash,
                hash,
                version_id: None,
                unchanged: true,
                registry_reloaded: true,
                history_warning: None,
            }));
        }
        if c.key == FileKey::User && new.chars().count() > super::MAX_USER_CHARS {
            return Ok(Locked::Err(CommitError::Refused("服務對象介紹最多 4,000 個字".into())));
        }
        if new.len() > c.key.max_bytes() {
            return Ok(Locked::Err(CommitError::Refused(format!("內容太長：最多 {} KB", c.key.max_bytes() / 1024))));
        }
        if c.key == FileKey::AgentToml
            && let Err(e) = crate::product_policy::validate_write(c.home, &path, &current, &new)
        {
            return Ok(Locked::Err(CommitError::Refused(e)));
        }
        // Covers structured updates, advanced KV, raw edits, AI proposals,
        // history restores and the out-of-process MCP writer under the same lock.
        let tier_permit = if c.key == FileKey::AgentToml {
            match crate::model_tier::save::check_text(c.home, c.agent_id, &current, &new) {
                Ok(permit) => Some(permit),
                Err(error) => return Ok(Locked::Err(CommitError::Refused(error.encode()))),
            }
        } else { None };
        if c.key == FileKey::AgentToml {
            let table = match new.parse::<toml::Table>() {
                Ok(table) => table,
                Err(_) => return Ok(Locked::Err(CommitError::Refused("invalid agent.toml; connection ownership cannot be verified".into()))),
            };
            if let Err(e) = crate::disconnect_forget::connections::mark_config_connecting(c.home, &table, Some(c.agent_id)) {
                return Ok(Locked::Err(CommitError::Refused(e)));
            }
        }
        // Re-check live browser authority and persist the dedicated audit
        // before history or publication. Failure leaves agent.toml untouched.
        if let Err(error) = crate::approval::standing_send::lifecycle::file_change(&path, &current, &new) {
            return Ok(Locked::Err(CommitError::Failed(error)));
        }
        let before_replace = if let Some(checks) = odoo_access_guard {
            if let Err(e) = (checks.authorize_and_audit)(&current, &new) {
                return Ok(Locked::Err(CommitError::Refused(e)));
            }
            Some(checks.recheck)
        } else { None };
        // Keep rollback material first; transactional versions stay provisional
        // until the publication callback (including its DB commit) succeeds.
        let meta = VersionMeta {
            user_id: c.meta.user_id.clone(),
            source: c.meta.source.to_string(),
            verdict: c.meta.verdict,
            reason_categories: c.meta.reason_categories.clone(),
            confirm_reason: c.meta.confirm_reason.clone(),
            approval_id: c.meta.approval_id.clone(),
            decided_by: c.meta.decided_by.clone(),
        };
        let version_id = match history::discard_provisional(c.home, c.agent_id, &c.key)
            .and_then(|_| history::ensure_initial(c.home, c.agent_id, &c.key, &current, keep))
            .and_then(|_| if transactional_publication.is_some() {
                history::record_provisional(c.home, c.agent_id, &c.key, &new, &meta)
            } else {
                history::record(c.home, c.agent_id, &c.key, &new, &meta, keep)
            })
        {
            Ok(id) => id,
            Err(e) => return Ok(Locked::Err(CommitError::Failed(e))),
        };
        let mut history_warning = None;
        if !accept_current {
            if bound.is_some() && skill_binding(c).ok() != Some(bound.clone()) {
                return Ok(Locked::Err(CommitError::Refused("the skill folder changed while saving; nothing was written".into())));
            }
            // History persistence can take time. Recheck the live session
            // once more immediately before publishing the Odoo access edit.
            if let Some(recheck) = before_replace {
                if let Err(e) = recheck() {
                    return Ok(Locked::Err(CommitError::Refused(e)));
                }
            }
            if let Some(permit) = &tier_permit {
                if let Err(error) = permit.revalidate() {
                    return Ok(Locked::Err(CommitError::Refused(error.encode())));
                }
            }
            if let Some(publish) = transactional_publication {
                let result = if let Some(permit) = &tier_permit {
                    crate::model_tier::save::publish(permit, || publish(&path, &current, &new))
                } else { publish(&path, &current, &new) };
                if let Err(error) = result {
                    return Ok(Locked::Err(CommitError::Failed(error)));
                }
                if let Err(error) = history::finalize(c.home, c.agent_id, &c.key, &version_id, keep) {
                    warn!(agent = c.agent_id, %error, "publication committed; history reconciliation pending");
                    history_warning = Some(error);
                }
            } else {
                if let Some(permit) = &tier_permit {
                    if let Err(error) = crate::model_tier::save::publish(permit, ||
                        crate::handlers::config_commit::replace_owner_only(&path, &new).map_err(|error| error.to_string())) {
                        return Ok(Locked::Err(CommitError::Refused(error)));
                    }
                } else {
                    crate::handlers::config_commit::replace_owner_only(&path, &new)?;
                }
            }
        }
        // The file already landed. Skip derived baseline work if authority was revoked.
        if duduclaw_mcp_boundary::io_authority::verify_before_io().is_ok() {
            update_baseline(c, &before_hash);
        }
        Ok(Locked::Done(Outcome {
            before: current,
            after: new,
            before_hash,
            hash,
            version_id: Some(version_id),
            unchanged: false,
            registry_reloaded: false,
            history_warning,
        }))
    };
    let result = match lock_wait {
        None => duduclaw_core::with_file_lock(&anchor, locked_section),
        Some(wait) => match duduclaw_core::with_file_lock_timeout(&anchor, wait, locked_section) {
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => return Err(lock_timeout_error(c, wait)),
            other => other,
        },
    };
    match result {
        Ok(Locked::Done(o)) => {
            crate::native_sessions::sweep::config_committed(&path);
            if !o.unchanged {
                audit_changed(c, &o);
            }
            Ok(o)
        }
        Ok(Locked::Err(e)) => Err(e),
        Err(e) => Err(CommitError::Failed(format!("cannot write {}: {e}", c.key.file_name()))),
    }
}

/// The advisory lock file's anchor. A skill's folder is writable by the
/// employee, so its lock lives outside, next to its versions
/// (`agent_file_history/<agent>/locks/<skill dir>.lock`). Writers that do
/// not use this module (the custom-skill flow, the employee's own skill
/// tools) do not take this lock.
fn lock_anchor(c: &Commit<'_>, path: &Path) -> std::path::PathBuf {
    if c.key.is_skill() {
        return c.home.join("agent_file_history").join(c.agent_id).join("locks").join(c.key.history_dir());
    }
    path.to_path_buf()
}

/// `Some(binding)` for a skill, `None` for every other file.
fn skill_binding(c: &Commit<'_>) -> Result<Option<super::skills::Binding>, String> {
    let FileKey::Skill(p) = &c.key else { return Ok(None) };
    super::skills::bind(&super::agent_dir(c.home, c.agent_id)?, p).map(Some)
}

/// Still under the file lock, so nobody can slip a write in between.
fn update_baseline(c: &Commit<'_>, before_hash: &str) {
    let Some(doc) = c.key.protected_doc() else { return };
    let Ok(dir) = super::agent_dir(c.home, c.agent_id) else { return };
    let result = match c.baseline {
        Baseline::Accept | Baseline::AcceptCurrent => soul_guard::accept_doc_change(doc, c.agent_id, &dir).map(|_| true),
        Baseline::AcceptIfWasIntact => soul_guard::accept_if_was_intact(doc, c.agent_id, &dir, before_hash),
    };
    if let Err(e) = result {
        warn!(agent = c.agent_id, file = c.key.file_name(), "baseline update failed after a write: {e}");
    }
}

fn audit_changed(c: &Commit<'_>, o: &Outcome) {
    let hunks = super::diff::line_diff(&o.before, &o.after);
    let (added, removed) = super::diff::counts(&hunks);
    crate::security_autopilot::audit_and_emit(
        c.home,
        &duduclaw_security::audit::AuditEvent::new(
            "agent_file_changed",
            c.agent_id,
            c.meta.severity.clone(),
            json!({
                "agent_id": c.agent_id,
                "file": c.key.as_str(),
                "user_id": c.meta.user_id,
                "source": c.meta.source,
                "before_sha": o.before_hash,
                "after_sha": o.hash,
                "size_before": o.before.len(),
                "size_after": o.after.len(),
                "lines_added": added,
                "lines_removed": removed,
                "verdict": c.meta.verdict.map(Verdict::as_str),
                "basis": c.meta.basis,
                "reason_categories": c.meta.reason_categories,
                "confirm_reason": c.meta.confirm_reason,
                "approval_id": c.meta.approval_id,
                "decided_by": c.meta.decided_by,
                "version_id": o.version_id,
            }),
        ),
    );
}

/// Re-scan the registry so the next turn sees the change. RELIABLE, not
/// best-effort: the gateway has no periodic rescan, so a skipped one leaves
/// every consumer on the old config until a restart. Retries transient scan
/// errors inline before giving up.
pub(crate) async fn rescan_registry_reliably(registry: &Arc<RwLock<AgentRegistry>>, agent_id: &str) -> bool {
    for attempt in 1..=3u32 {
        let mut reg = registry.write().await;
        match reg.scan().await {
            Ok(()) => return true,
            Err(e) => {
                warn!(agent_id, attempt, error = %e, "registry rescan failed after a profile file write — retrying");
                drop(reg);
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
        }
    }
    warn!(agent_id, "registry rescan failed 3× — the change is saved but takes effect after the next successful scan");
    false
}

/// A committed deletion must take effect even when the scan cannot complete.
/// Caller retains the lifecycle locks so this cannot evict a new incarnation.
pub(crate) async fn rescan_registry_after_delete(registry: &Arc<RwLock<AgentRegistry>>, agent_id: &str) -> bool {
    registry.write().await.remove_deleted(agent_id);
    let reloaded = rescan_registry_reliably(registry, agent_id).await;
    if !reloaded { registry.write().await.remove_deleted(agent_id); }
    reloaded
}

/// Run the blocking part (the advisory file lock, `users.db`, file IO) off
/// the async worker when the runtime allows it (`block_in_place` on a
/// multi-threaded runtime); on a current-thread runtime it runs inline. The
/// closures borrow from the caller, so `spawn_blocking` (which needs
/// `'static`) is not an option here.
pub(crate) fn run_blocking<T>(f: impl FnOnce() -> T) -> T {
    let authority = duduclaw_mcp_boundary::io_authority::capture();
    let run = || authority.run(f);
    match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => tokio::task::block_in_place(run),
        _ => run(),
    }
}

/// The whole write: per-file in-process lock, [`commit_locked`], then the
/// registry rescan and the channel notice.
pub(crate) async fn commit(
    registry: &Arc<RwLock<AgentRegistry>>,
    c: Commit<'_>,
    render: impl FnOnce(&str) -> Result<String, String>,
    guard: impl FnOnce() -> Result<(), String>,
) -> Result<Outcome, CommitError> {
    commit_within(registry, c, render, guard, None).await
}

/// [`commit`] with an optional hard bound on **both** lock waits (the
/// in-process per-file mutex and the cross-process advisory file lock, one
/// shared budget): `Some(d)` gives up after `d` with a [`LOCK_WAIT_TIMEOUT`]
/// error and nothing written; `None` waits as long as it takes.
/// RM-027 round 5: every `agent.toml` write made while the global org lock
/// is held passes `Some`, so a stuck writer can never pin the org lock.
pub(crate) async fn commit_within(
    registry: &Arc<RwLock<AgentRegistry>>,
    c: Commit<'_>,
    render: impl FnOnce(&str) -> Result<String, String>,
    guard: impl FnOnce() -> Result<(), String>,
    lock_wait: Option<std::time::Duration>,
) -> Result<Outcome, CommitError> {
    commit_within_policy(registry, c, render, guard, lock_wait, None).await
}

// Private capability: generic callers cannot opt out of the widening guard.
struct OdooAccessGuard<'a> {
    authorize_and_audit: Box<dyn FnOnce(&str, &str) -> Result<(), String> + Send + 'a>,
    recheck: Box<dyn FnOnce() -> Result<(), String> + Send + 'a>,
}

/// Dedicated per-employee Odoo adapter. Only Odoo permission keys may differ, and
/// the caller must recheck its live Admin session and audit in the callback.
pub(crate) async fn commit_odoo_agent_access(
    registry: &Arc<RwLock<AgentRegistry>>,
    c: Commit<'_>,
    table: &toml::Table,
    authorize_and_audit: impl FnOnce(&str, &str) -> Result<(), String> + Send,
    recheck: impl FnOnce() -> Result<(), String> + Send,
) -> Result<Outcome, CommitError> {
    if c.key != FileKey::AgentToml || c.expected_hash.is_none() {
        return Err(CommitError::Refused("Odoo access requires an existing agent.toml snapshot".into()));
    }
    commit_within_policy(registry, c,
        |current| crate::handlers::config_commit::render_preserving(current, table),
        || Ok(()), None, Some(OdooAccessGuard {
            authorize_and_audit: Box::new(authorize_and_audit), recheck: Box::new(recheck),
        }),
    ).await
}

/// Compare exact retained text, not just parsed values. Also require a lossless
/// parse/render round trip, so serializer normalization cannot mask a change.
/// Unsupported layouts fail closed rather than rewriting unrelated bytes.
pub(crate) fn require_only_odoo_agent_access_edit(before: &str, after: &str) -> Result<(), String> {
    fn retained(text: &str) -> Result<String, String> {
        let mut doc = text.parse::<toml_edit::DocumentMut>().map_err(|e| e.to_string())?;
        if doc.to_string() != text {
            return Err("Odoo access cannot preserve this agent.toml layout".into());
        }
        if let Some(odoo) = doc.get_mut("odoo") {
            let table = odoo.as_table_like_mut().ok_or("Invalid agent Odoo table")?;
            for key in ["act_as_requester", "permission_override", "module_permissions", "read_only_models", "high_risk_actions"] {
                table.remove(key);
            }
            if table.is_empty() { doc.remove("odoo"); }
        }
        Ok(doc.to_string())
    }
    if retained(before)? != retained(after)? {
        return Err("Only Odoo agent permission settings may change".into());
    }
    Ok(())
}

async fn commit_within_policy(
    registry: &Arc<RwLock<AgentRegistry>>,
    c: Commit<'_>,
    render: impl FnOnce(&str) -> Result<String, String>,
    guard: impl FnOnce() -> Result<(), String>,
    lock_wait: Option<std::time::Duration>,
    odoo_access_guard: Option<OdooAccessGuard<'_>>,
) -> Result<Outcome, CommitError> {
    let lock = super::file_mutex(c.home, c.agent_id, &c.key);
    let started = std::time::Instant::now();
    let _held = match lock_wait {
        None => lock.lock().await,
        Some(wait) => tokio::time::timeout(wait, lock.lock())
            .await
            .map_err(|_| lock_timeout_error(&c, wait))?,
    };
    // The file lock gets what is left of the same budget (one bound total).
    let file_wait = lock_wait.map(|wait| wait.saturating_sub(started.elapsed()));
    let mut out = run_blocking(|| {
        commit_locked_inner(&c, render, guard, false, file_wait, odoo_access_guard, None)
    })?;
    let deleted = c.key == FileKey::AgentToml && out.after.parse::<toml::Table>().ok()
        .and_then(|table| table.get("agent")?.get("status")?.as_str().map(|s| s == "deleted")) == Some(true);
    if deleted {
        out.registry_reloaded = rescan_registry_after_delete(registry, c.agent_id).await;
    }
    if out.unchanged {
        return Ok(out);
    }
    if !deleted { out.registry_reloaded = rescan_registry_reliably(registry, c.agent_id).await; }
    match c.key {
        FileKey::Contract => crate::pending_agent_notice::mark_contract_changed(c.home, c.agent_id),
        FileKey::AgentToml => {}
        _ => crate::pending_agent_notice::mark_profile_changed(c.home, c.agent_id),
    }
    crate::security_autopilot::emit_config_changed();
    Ok(out)
}
