//! Preset binding mutation and publication live with their save gate.
//! No caller-supplied authorization callback crosses the public API.
use std::{collections::BTreeSet, io, path::{Path, PathBuf}};
use duduclaw_core::preset::*;
use duduclaw_core::with_file_lock;
use super::{SavePermit, SaveRefusal, TierRefusal};

struct BindingAuthority {
    permit: SavePermit,
    home: PathBuf,
    connection: Option<rusqlite::Connection>,
    epoch: Option<duduclaw_auth::model_tier_epoch::AuthorityEpoch>,
}
impl Drop for BindingAuthority {
    fn drop(&mut self) {
        if let Some(connection) = &self.connection { let _ = connection.execute_batch("ROLLBACK"); }
    }
}
impl BindingAuthority {
    fn revalidate(&self) -> io::Result<()> {
        self.permit.revalidate().map_err(io::Error::other)?;
        let epoch = match &self.connection {
            Some(connection) => Some(duduclaw_auth::model_tier_epoch::read(connection)
                .map_err(|_| io::Error::other(SaveRefusal::new("preset", TierRefusal::AuthorityRecoveryRequired)))?),
            None => super::super::caps::epoch(&self.home)
                .map_err(|e| io::Error::other(SaveRefusal::new("preset", e)))?,
        };
        if epoch != self.epoch {
            return Err(io::Error::other(SaveRefusal::new("preset", TierRefusal::CapsUnreadable)));
        }
        Ok(())
    }
}

/// Called only under this module's binding-file lock, before any publication. Check
/// each changed directory against the prospective store, including removals.
fn check(home: &Path, before: &PresetBindingStore, after: &PresetBindingStore) -> io::Result<BindingPermit> {
    let check = || -> Result<BindingPermit, SaveRefusal> {
        let (connection, epoch) = if super::super::caps::database_missing(home)
            .map_err(|e| SaveRefusal::new("preset", e))? {
            (None, None)
        } else {
            let connection = rusqlite::Connection::open_with_flags(home.join("users.db"),
                rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX)
                .map_err(|_| super::malformed("preset"))?;
            connection.execute_batch("BEGIN IMMEDIATE").map_err(|_| super::malformed("preset"))?;
            let epoch = duduclaw_auth::model_tier_epoch::read(&connection)
                .map_err(|_| SaveRefusal::new("preset", TierRefusal::AuthorityRecoveryRequired))?;
            (Some(connection), Some(epoch))
        };
        let mut permit = BindingAuthority { permit: SavePermit(Vec::new()), home: home.into(), connection, epoch };
        let global = super::global_text(home)?;
        let agents: BTreeSet<_> = before.iter().chain(after.iter()).map(|(id, _)| id.as_str()).collect();
        for agent in agents {
            if before.get(agent) == after.get(agent) { continue; }
            if !duduclaw_core::is_valid_agent_id(agent) { return Err(super::malformed("preset")); }
            let text = std::fs::read_to_string(home.join("agents").join(agent).join("agent.toml"))
                .map_err(|_| super::malformed("preset"))?;
            let old = super::with_global_team(&super::effective_text_with_bindings(home, agent, &text, before)?, &global)?;
            let new = super::with_global_team(&super::effective_text_with_bindings(home, agent, &text, after)?, &global)?;
            let changed = super::changed_models(home, &old, &new)?;
            let borrowed: Vec<_> = changed.iter().map(|(field, model)| (field.as_str(), model.as_str())).collect();
            permit.permit.0.extend(super::check_save(home, agent, &borrowed)?.0);
        }
        Ok(BindingPermit::Checked(permit))
    };
    let permit = check().map_err(io::Error::other)?;
    permit.revalidate()?;
    Ok(permit)
}

// Private concrete capability: only check() can construct a production variant.
enum BindingPermit {
    Checked(BindingAuthority),
    #[cfg(test)]
    Fixture,
}
impl BindingPermit {
    fn revalidate(&self) -> io::Result<()> {
        match self {
            Self::Checked(authority) => authority.revalidate(),
            #[cfg(test)]
            Self::Fixture => Ok(()),
        }
    }
}

/// Bind after checking the final prospective store under the binding lock.
pub fn bind(home: &Path, agent_id: &str, agent_dir: &Path, preset_ref: &str,
    actor: &str, reason: &str) -> Result<BindOutcome, PresetError> {
    bind_inner(home, agent_id, agent_dir, preset_ref, actor, reason, |before, after| check(home, before, after))
}

/// Unbind only if the newly exposed effective model is allowed.
pub fn unbind(home: &Path, agent_id: &str, actor: &str, reason: &str) -> io::Result<Option<PresetBinding>> {
    unbind_inner(home, agent_id, actor, reason, |before, after| check(home, before, after))
}

#[cfg(test)]
pub(crate) fn fixture_bind(home: &Path, agent_id: &str, agent_dir: &Path, preset_ref: &str,
    actor: &str, reason: &str) -> Result<BindOutcome, PresetError> {
    bind_inner(home, agent_id, agent_dir, preset_ref, actor, reason, |_, _| Ok(BindingPermit::Fixture))
}

#[cfg(test)]
pub(crate) fn fixture_unbind(home: &Path, agent_id: &str, actor: &str, reason: &str) -> io::Result<Option<PresetBinding>> {
    unbind_inner(home, agent_id, actor, reason, |_, _| Ok(BindingPermit::Fixture))
}

fn write_atomic(path: &Path, content: &str, permit: &BindingPermit) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, content)?;
    if let Err(e) = permit.revalidate().and_then(|_| std::fs::rename(&tmp, path)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

fn mutate_bindings<T>(home: &Path,
    f: impl FnOnce(&mut PresetBindingStore) -> T,
    authorize: impl FnOnce(&PresetBindingStore, &PresetBindingStore) -> io::Result<BindingPermit>,
) -> io::Result<T> {
    duduclaw_core::config::create_home_dir(home)?;
    let _authority = duduclaw_core::authority_coordinator::AuthorityCoordinator::new(home).write()?;
    let path = bindings_path(home);
    with_file_lock(&path, || {
        // A corrupt store must not silently discard another employee's binding.
        let before = load_bindings_checked(home).map_err(io::Error::other)?;
        let mut store = before.clone();
        let out = f(&mut store);
        // Persist the isolation fence before check() takes BEGIN IMMEDIATE on
        // the same database. Both operations remain under the writer locks;
        // opening a second write transaction after check() would self-deadlock.
        duduclaw_core::isolation_policy::fence_change(home)?;
        let permit = authorize(&before, &store)?;
        publish_bindings(&path, &store, &permit)?;
        Ok(out)
    })
}

fn publish_bindings(path: &Path, store: &PresetBindingStore, permit: &BindingPermit) -> io::Result<()> {
    permit.revalidate()?;
    write_atomic(path, &serialize_bindings(store), permit)
}

/// Append one binding-change record to the history JSONL. Best-effort: a
/// history-write failure is logged, never fails the binding operation
/// itself (the binding store write already committed).
fn append_history(home: &Path, entry: &serde_json::Value) {
    let path = bindings_history_path(home);
    let Ok(line) = serde_json::to_string(entry) else { return };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = with_file_lock(&path, || {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&path)?;
        writeln!(f, "{line}")
    });
}

/// Bind `agent_id` to `preset_ref` (a preset id under `<home>/presets/`).
///
/// Validates the preset resolves and carries no org-authority fields before
/// writing anything (fail-closed: a bad preset never becomes a binding).
/// Writes the binding store and appends a history record. Does **not** write
/// the `agent.toml` mirror, an audit event, or an Activity Feed row — those
/// belong to the command/RPC caller.
fn bind_inner(
    home: &Path,
    agent_id: &str,
    agent_dir: &Path,
    preset_ref: &str,
    actor: &str,
    reason: &str,
    authorize: impl FnOnce(&PresetBindingStore, &PresetBindingStore) -> io::Result<BindingPermit>,
) -> Result<BindOutcome, PresetError> {
    let parsed = load_preset(home, preset_ref)?;

    let agent_table: toml::value::Table = std::fs::read_to_string(agent_dir.join("agent.toml"))
        .ok()
        .and_then(|s| s.parse::<toml::Table>().ok())
        .unwrap_or_default();
    let changed_fields = diff_overridden_fields(&parsed.config, &agent_table);

    let now = chrono::Utc::now().to_rfc3339();
    let binding = PresetBinding {
        preset_id: parsed.meta.id.clone(),
        version: parsed.meta.version.clone(),
        content_sha256: parsed.content_sha256.clone(),
        bound_at: now.clone(),
        bound_by: actor.to_string(),
        reason: reason.to_string(),
    };

    let agent_key = agent_id.to_string();
    let binding_for_store = binding.clone();
    let previous = mutate_bindings(home, move |store| {
        let prev = store.get(&agent_key).cloned();
        store.set(agent_key, binding_for_store);
        prev
    }, authorize)
    .map_err(|e| PresetError::Invalid(format!("寫入 preset_bindings.toml 失敗: {e}")))?;

    append_history(
        home,
        &serde_json::json!({
            "ts": now,
            "agent_id": agent_id,
            "action": "bind",
            "from": previous.as_ref().map(binding_json),
            "to": binding_json(&binding),
            "actor": actor,
            "reason": reason,
            "changed_fields": changed_fields,
        }),
    );

    Ok(BindOutcome { binding, previous, changed_fields })
}

/// Remove `agent_id`'s binding (back to fully per-agent `agent.toml`).
/// `Ok(None)` when there was nothing bound.
fn unbind_inner(
    home: &Path,
    agent_id: &str,
    actor: &str,
    reason: &str,
    authorize: impl FnOnce(&PresetBindingStore, &PresetBindingStore) -> io::Result<BindingPermit>,
) -> io::Result<Option<PresetBinding>> {
    let agent_key = agent_id.to_string();
    let removed = mutate_bindings(home, move |store| store.remove(&agent_key), authorize)?;
    if let Some(prev) = &removed {
        append_history(
            home,
            &serde_json::json!({
                "ts": chrono::Utc::now().to_rfc3339(),
                "agent_id": agent_id,
                "action": "unbind",
                "from": binding_json(prev),
                "to": serde_json::Value::Null,
                "actor": actor,
                "reason": reason,
                "changed_fields": Vec::<String>::new(),
            }),
        );
    }
    Ok(removed)
}

fn binding_json(b: &PresetBinding) -> serde_json::Value {
    serde_json::json!({
        "preset_id": b.preset_id,
        "version": b.version,
        "content_sha256": b.content_sha256,
        "bound_at": b.bound_at,
        "bound_by": b.bound_by,
        "reason": b.reason,
    })
}
