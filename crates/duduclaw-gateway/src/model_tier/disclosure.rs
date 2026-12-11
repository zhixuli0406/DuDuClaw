//! Refusal details belong to the authenticated response audience, never to an
//! employee identity or a writer's untrusted audit label. No scope means redact.
use std::path::{Path, PathBuf};
use duduclaw_auth::{UserContext, UserRole};
use super::{ModelTierConfig, TierLevel};
tokio::task_local! { static AUDIENCE: (PathBuf, UserContext, Option<String>); }

pub(crate) fn scope<F: std::future::Future>(home: &Path, caller: &UserContext, agent: Option<&str>, future: F)
    -> impl std::future::Future<Output = F::Output> {
    AUDIENCE.scope((home.to_owned(), caller.clone(), agent.map(str::to_owned)), Box::pin(future))
}

pub(super) fn may_disclose(cap: &TierLevel) -> bool {
    AUDIENCE.try_with(|(home, caller, agent)| allowed(home, caller, agent.as_deref(), cap)).unwrap_or(false)
}

fn allowed(home: &Path, caller: &UserContext, agent: Option<&str>, cap: &TierLevel) -> bool {
    let Ok(conn) = crate::review_evidence::audience::readonly_db(&home.join("users.db")) else { return false; };
    let Ok(tx) = conn.unchecked_transaction() else { return false; };
    if duduclaw_auth::model_tier_caps::require_cap_admin(&tx, caller).is_ok() { return true; }
    if duduclaw_auth::model_tier_caps::require_cap_role(&tx, caller, UserRole::Employee).is_err() { return false; }
    let Ok(config) = ModelTierConfig::read(home) else { return false; };
    let Ok(own) = duduclaw_auth::model_tier_caps::member_model_caps(&tx, &caller.user_id) else { return false; };
    let Ok(Some(id)) = own.effective_cap(|id| config.level_index(id)) else { return false; };
    if id != cap.id || !config.levels().iter().any(|level| level == cap) { return false; }
    // Knowing the same tier is not proof that this caller supplied the limit.
    // Require an actual Owner binding and exactly one limiting Owner: caller.
    let Some(agent) = agent.filter(|id| duduclaw_core::is_valid_agent_id(id)) else { return false; };
    let owner: Result<bool, _> = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM user_agent_bindings WHERE user_id=?1 AND agent_name=?2 AND access_level='owner')",
        rusqlite::params![caller.user_id, agent], |row| row.get(0));
    if !matches!(owner, Ok(true)) { return false; }
    let Ok(owners) = super::caps::read_in(&tx, agent) else { return false; };
    let limits: Result<Vec<_>, _> = owners.members.iter()
        .map(|owner| owner.effective_cap(|id| config.level_index(id))).collect();
    let Ok(limits) = limits else { return false; };
    limits.iter().filter(|id| id.as_deref() == Some(cap.id.as_str())).count() == 1
}

/// Carry only the host-established response audience through synchronous save
/// workers. Detached runtime tasks deliberately do not inherit this scope.
pub(crate) fn spawn_blocking<F, T>(work: F) -> tokio::task::JoinHandle<T>
where F: FnOnce() -> T + Send + 'static, T: Send + 'static {
    let audience = AUDIENCE.try_with(Clone::clone).ok();
    tokio::task::spawn_blocking(move || match audience {
        Some(audience) => AUDIENCE.sync_scope(audience, work),
        None => work(),
    })
}
