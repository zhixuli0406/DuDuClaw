//! Host-owned owner-question admission. Persistence and delivery are separate.
pub mod route;
pub mod dispatch_barrier;
pub(crate) mod config;
pub(crate) mod state;
pub(crate) mod store;
pub(crate) mod stats;
pub(crate) mod chat;
mod backend;
pub(crate) mod schedule;
pub(crate) mod background;

/// Explicit goal-run provenance, installed only by the gateway's goal driver.
/// Accounting attribution and system sender names never establish this scope.
#[derive(Clone, Debug)]
pub(crate) struct GoalSource {
    pub task_id: String,
    pub owner_user_id: Option<String>,
}

tokio::task_local! {
    static GOAL_SOURCE: (String, Option<GoalSource>);
}

/// Integration point for the goal driver: pass the task read for this run,
/// after its normal admission checks. Nested calls to another employee cannot
/// borrow it. This does not grant scheduled-mail or isolation authority.
pub(crate) async fn scope_goal<F: std::future::Future>(
    task: &crate::task_store::TaskRow, future: F,
) -> F::Output {
    let source = (task.goal_mode && task.status == "in_progress"
        && matches!(task.kind, crate::task_store::TaskKind::Task | crate::task_store::TaskKind::Goal)
        && crate::turn_context::valid_turn_id(&task.id)
        && task.claimed_by.as_deref().is_none_or(|agent| agent == task.assigned_to))
        .then(|| GoalSource {
            task_id: task.id.clone(),
            owner_user_id: task.on_behalf_of.as_deref().and_then(|p| p.strip_prefix("user:"))
                .filter(|user| duduclaw_core::HumanPrincipal::user(user).is_some())
                .map(str::to_owned),
        });
    GOAL_SOURCE.scope((task.assigned_to.clone(), source), future).await
}

pub(crate) fn current_goal_for(agent: &str) -> Option<GoalSource> {
    GOAL_SOURCE.try_with(|(target, source)| (target == agent).then(|| source.clone()).flatten())
        .ok().flatten()
}

pub(crate) mod text;
pub(crate) mod surface;
pub(crate) mod routed;
pub(crate) mod channel;
pub(crate) mod timeout;
pub(crate) mod resume;
#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod matrix_tests;
