//! Model tier policy and read-only authorization. Callers must check the actual
//! model selected for execution; dispatch and save hooks use the same gate.
//! `require` returns a `TierPermit`, not a delivery grant: 217-P4 hook points
//! must call `TierPermit::revalidate` immediately before runtime/CLI handoff.
mod caps;
pub(crate) mod disclosure;
pub mod config;
pub mod gate;
pub mod remote;
pub mod save;
pub use save::check_save;

pub use config::{ModelTierConfig, TierConfigUnreadable, TierLevel};
pub use gate::{evaluate, require, TierPermit, TierRefusal, TierSite};

// A role member must retain every initiating employee's ceiling even though
// its execution identity is an ephemeral employee with no Owner bindings.
tokio::task_local! { static OWNERS: Vec<String>; }
pub(crate) fn owner_subjects() -> Vec<String> { OWNERS.try_with(Clone::clone).unwrap_or_default() }
pub(crate) fn scope_owner<F: std::future::Future>(agent: &str, future: F) -> impl std::future::Future<Output = F::Output> {
    let mut owners = owner_subjects();
    if !owners.iter().any(|id| id == agent) { owners.push(agent.to_owned()); }
    OWNERS.scope(owners, Box::pin(future))
}

/// Restore host-owned ancestry across a detached model task.
pub(crate) fn restore_owners<F: std::future::Future>(owners: Vec<String>, future: F)
    -> impl std::future::Future<Output = F::Output> {
    let mut merged = owner_subjects();
    for owner in owners { if !merged.contains(&owner) { merged.push(owner); } }
    OWNERS.scope(merged, Box::pin(future))
}

/// Only genuinely employee-less jobs use None. Operation labels are never
/// employee identities; callers with a directory must supply its registry ID.
pub(crate) fn agent<'a>(directory: Option<&std::path::Path>, id: &'a str) -> Option<&'a str> {
    if directory.is_none() && crate::runtime_dispatch::in_utility_call() { return None; }
    if directory.is_some() || !id.is_empty() { Some(id) } else { None }
}

#[cfg(test)]
mod parity_tests;
#[cfg(test)]
mod primitive_parity_tests;

/// Candidate denial can skip an exceeded model, but broken authority/config
/// stops the entire chain even if a later read might happen to recover.
pub(crate) fn filter_candidates(home: &std::path::Path, agent: &str, candidates: Vec<String>)
    -> Result<Vec<String>, TierRefusal> {
    let mut allowed = Vec::new();
    let mut exceeded = None;
    for model in candidates {
        match crate::model_tier::require(home, Some(agent), &model, TierSite::DirectApi)
            .and_then(|permit| permit.revalidate()) {
            Ok(()) => allowed.push(model),
            Err(error @ (TierRefusal::Exceeded { .. } | TierRefusal::ExceededRedacted)) => exceeded = Some(error),
            Err(error) => return Err(error),
        }
    }
    if allowed.is_empty() { if let Some(error) = exceeded { return Err(error); } }
    Ok(allowed)
}
