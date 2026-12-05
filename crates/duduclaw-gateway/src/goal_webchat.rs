//! Goal write-back to a proven, signed-in originating WebChat conversation.
use std::path::Path;
use serde_json::json;
use crate::{goal_notify::NotifyOutcome, task_store::TaskRow};

/// Owner default is ON for readable config with an absent key. Missing or
/// malformed config, a malformed dashboard section or non-boolean key is OFF.
pub(crate) fn enabled(home: &Path) -> bool {
    let Ok(raw) = std::fs::read_to_string(home.join("config.toml")) else { return false; };
    enabled_content(&raw)
}

fn enabled_content(raw: &str) -> bool {
    let Ok(table) = raw.parse::<toml::Table>() else { return false; };
    let Some(section) = table.get("dashboard") else { return true; };
    let Some(section) = section.as_table() else { return false; };
    section.get("task_webchat_writeback").map_or(true, |v| v.as_bool() == Some(true))
}

pub(crate) fn audit(home: &Path, agent: &str, task: &str, session: Option<&str>, outcome: &str) {
    // A one-way tag identifies repeat drops without storing the session id.
    let session = session.map(crate::webchat::webchat_owner_tag);
    duduclaw_security::audit::append_audit_event(home,
        &duduclaw_security::audit::AuditEvent::new("goal_webchat_writeback", agent,
            duduclaw_security::audit::Severity::Info,
            json!({"task_id": task, "session": session, "outcome": outcome})));
}

/// Called again at the transactional write boundary. No source fallback.
pub(crate) fn admitted(home: &Path, task: &TaskRow) -> Result<crate::recipient_guard::origin::OriginProof, String> {
    if !enabled(home) { return Err("writeback_disabled".into()); }
    crate::recipient_guard::origin::verify_webchat_goal(home, task).map_err(|e| e.code().to_owned())
}

pub(crate) async fn deliver(home: &Path, task: &TaskRow, event: &str, text: &str) -> NotifyOutcome {
    let result = match admitted(home, task) {
        Err(reason) => Err(reason),
        Ok(proof) => crate::scheduled_webchat::deliver_goal(home, task, &proof.recipient, event, text).await,
    };
    record(home, task, result).await
}

pub(crate) async fn refused(
    home: &Path, task: &TaskRow, denial: crate::recipient_guard::origin::OriginDenial,
) -> NotifyOutcome {
    record(home, task, Err(denial.code().to_owned())).await
}

async fn record(home: &Path, task: &TaskRow, result: Result<(), String>) -> NotifyOutcome {
    let outcome = match &result {
        Ok(()) => "delivered".to_owned(),
        Err(reason) => format!("dropped:{reason}"),
    };
    audit(home, &task.assigned_to, &task.id, task.source_chat_id.as_deref(), &outcome);
    if let Ok(store) = crate::task_store::TaskStore::open(home) {
        let _ = store.append_activity(&crate::task_store::ActivityRow {
            id: uuid::Uuid::new_v4().to_string(), event_type: "goal.writeback".into(),
            agent_id: task.assigned_to.clone(), task_id: Some(task.id.clone()),
            summary: if result.is_ok() { "任務通知已寫回來源對話" } else { "任務通知未寫回來源對話" }.into(),
            timestamp: chrono::Utc::now().to_rfc3339(),
            metadata: Some(json!({"outcome": outcome}).to_string()),
        }).await;
    }
    if result.is_ok() { NotifyOutcome::Sent } else { NotifyOutcome::NoTarget }
}

/// Resolve the audience as the actual owner, never as a generic web channel.
pub(crate) fn may_read(home: &Path, task: &TaskRow, owner: &str) -> bool {
    crate::review_evidence::audience::trusted_dashboard_principal(home, owner)
        .is_ok_and(|ctx| crate::handlers::task_privacy::task_audience_allows(home, &ctx, &task.id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writeback_default_on_but_unreadable_off() {
        for raw in ["", "[dashboard]", "[dashboard]\ntask_webchat_writeback=true"] {
            assert!(enabled_content(raw));
        }
        for raw in ["[", "dashboard=1", "[dashboard]\ntask_webchat_writeback=false",
            "[dashboard]\ntask_webchat_writeback='true'", "[dashboard]\ntask_webchat_writeback=1"] {
            assert!(!enabled_content(raw));
        }
        let home = tempfile::tempdir().unwrap();
        assert!(!enabled(home.path()));
    }
}
