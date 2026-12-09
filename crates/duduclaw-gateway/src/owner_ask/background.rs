//! Verified human answers for background work. Answers never carry grants.
use std::path::Path;
use chrono::Utc;
use super::{chat::REFUSED, state::{Answer, VerifiedAnswer}, store::{Ask, Store}};

pub(crate) fn authorize(home: &Path, ask: &Ask, user: &str) -> Result<(), String> {
    if !matches!(ask.kind.as_str(), "goal" | "schedule") { return Err(REFUSED.into()); }
    let live = crate::review_evidence::audience::trusted_dashboard_principal(home, user)?;
    if !live.has_agent_access(&ask.agent_id, duduclaw_auth::AccessLevel::Operator)
        || !(ask.owner_user_id.as_deref() == Some(user)
            || live.has_agent_access(&ask.agent_id, duduclaw_auth::AccessLevel::Owner)) {
        return Err(REFUSED.into());
    }
    if ask.kind == "goal" {
        let audience = crate::review_evidence::audience::task_audience(home, &ask.ref_id);
        if !crate::review_evidence::audience::dashboard_may_read_task(&live, &audience)
            || !crate::task_store::TaskStore::a2a_principal_allows(home, &ask.ref_id, &format!("user:{user}")) {
            return Err(REFUSED.into());
        }
    }
    Ok(())
}

/// All transports must authenticate before calling this function. It rechecks
/// live ownership/ACL and the work record rather than trusting a stale card.
pub(crate) async fn answer(home: &Path, id: &str, user: &str, surface: &str, answer: Answer,
    expected_revision: Option<&str>) -> Result<(), String> {
    let store = Store::existing(home)?;
    let ask = store.get(id)?.ok_or(REFUSED)?;
    authorize(home, &ask, user)?;
    if !ask.state.answerable() { return Err(REFUSED.into()); }
    match ask.kind.as_str() {
        "goal" => {
            if crate::dispatcher::goal_turn_active(home, &ask.ref_id).await? { return Err(REFUSED.into()); }
            let tasks = crate::task_store::TaskStore::open(home)?;
            let task = tasks.get_task(&ask.ref_id).await?.ok_or(REFUSED)?;
            let question = task.pending_question_json.as_deref()
                .and_then(|s| serde_json::from_str::<crate::task_store::PendingQuestion>(s).ok()).ok_or(REFUSED)?;
            if ask.owner_user_id.is_none() || task.status != "needs_human" || task.assigned_to != ask.agent_id
                || super::surface::goal_owner(home, &task).ok().as_deref() != ask.owner_user_id.as_deref()
                || question.owner_ask_id.as_deref() != Some(id)
                || expected_revision.is_some_and(|revision| revision != task.updated_at) {
                return Err(REFUSED.into());
            }
            let resolved = store.answer(id, VerifiedAnswer { by: user, surface, answer, elsewhere: false }, Utc::now())?
                .ok_or(REFUSED)?;
            // Conditional task transition cannot resurrect a concurrent stop.
            if !tasks.apply_owner_ask_resolution(&resolved).await? {
                store.cancel_work(id, Utc::now())?;
                return Err(REFUSED.into());
            }
        }
        "schedule" => {
            super::schedule::validate_answer(home, &ask).await?;
            store.answer(id, VerifiedAnswer { by: user, surface, answer, elsewhere: false }, Utc::now())?
                .ok_or(REFUSED)?;
            // The lock-holder scheduler resumes it through fresh admission.
        }
        _ => return Err(REFUSED.into()),
    }
    Ok(())
}

/// History cards are admitted against both the live account and the exact
/// stamped destination. A cleared/recreated session cannot inherit a card.
pub(crate) fn question_in_session(home: &Path, ask: &Ask, session: &str, user: &str) -> Result<(), String> {
    authorize(home, ask, user)?;
    let target = ask.delivered_surface.as_deref().and_then(|s| s.strip_prefix("webchat:"))
        .ok_or(REFUSED)?;
    if crate::scheduled_webchat::target_parts(target).0 != session { return Err(REFUSED.into()); }
    crate::scheduled_webchat::verify_delivery(home, &ask.agent_id, target)?;
    Ok(())
}
