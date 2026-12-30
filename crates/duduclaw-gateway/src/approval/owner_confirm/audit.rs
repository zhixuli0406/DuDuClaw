//! Decision metadata only: never write message bodies or edit notes to audit.
use super::{Category, OwnerProof};
use crate::approval::{ApprovalRecord, decision_service::{DecisionEnv, DecisionRefusal}};
use duduclaw_security::audit::{AuditEvent, Severity};
use serde_json::json;

pub(crate) async fn decided(env: &DecisionEnv, rec: &ApprovalRecord, proof: &OwnerProof,
    approve: bool,
) -> Result<(), DecisionRefusal> {
    let category = match proof.category() {
        Category::MailExternal => "mail_external", Category::MailInternal => "mail_internal",
        Category::ChatOnBehalf => "chat_on_behalf", Category::DriveWrite => "drive_write",
        Category::OdooAccounting => "odoo_accounting",
        Category::OdooMessage => "odoo_message", Category::ExternalApi => "external_api",
        Category::Delete => "delete", Category::Purchase => "purchase",
    };
    let details = json!({"approval_id":rec.id.as_str(), "kind":rec.action_kind,
        "category":category, "user_id":proof.user_id(), "surface":proof.surface(), "approve":approve,
        "edit_note":proof.answer().is_some(), "at":chrono::Utc::now().to_rfc3339()});
    let (home, db, user, agent) = (env.home.clone(), env.users.clone(), proof.user_id().to_owned(), rec.agent_id.clone());
    tokio::task::spawn_blocking(move || {
        let security = duduclaw_security::audit::try_append_audit_event(&home,
            &AuditEvent::new("approval_owner_decided", &agent, Severity::Info, details.clone()));
        let activity = db.as_ref().ok_or_else(|| "users database unavailable".to_owned())
            .and_then(|db| db.log_action(Some(&user), "approval.owner_decision", Some(&user), Some(&details.to_string()), None));
        if security.is_err() || activity.is_err() {
            return Err(DecisionRefusal::Internal("決定已記錄，但稽核紀錄未能完整儲存，請重新整理確認結果。".into()));
        }
        Ok(())
    }).await.map_err(|e| DecisionRefusal::Internal(e.to_string()))?
}

fn admit(user: &str) -> bool {
    use std::{collections::HashMap, sync::{Mutex, OnceLock}, time::{Duration, Instant}};
    static LIMIT: OnceLock<Mutex<HashMap<String, (Instant, u8)>>> = OnceLock::new();
    let now = Instant::now();
    let mut rows = LIMIT.get_or_init(Default::default).lock().unwrap_or_else(|p| p.into_inner());
    rows.retain(|_, (at, _)| now.duration_since(*at) < Duration::from_secs(60));
    let (_, count) = rows.entry(user.to_owned()).or_insert((now, 0));
    if *count >= 5 { return false; }
    *count += 1;
    true
}

pub(crate) async fn refused(home: &std::path::Path, user: &str, id: Option<&str>) {
    if !admit(user) { return; }
    // Malformed/untrusted ids are omitted, never copied into the audit stream.
    let id = id.and_then(|id| uuid::Uuid::parse_str(id).ok()).map(|id| id.to_string());
    let details = json!({"approval_id":id, "surface":"web", "reason":"request_failed",
        "principal":duduclaw_auth::otp::mask_target(user)});
    let home = home.to_path_buf();
    let result = tokio::task::spawn_blocking(move || duduclaw_security::audit::try_append_audit_event(
        &home, &AuditEvent::new("approval_owner_refused", "owner_confirm", Severity::Warning, details),
    )).await;
    if !matches!(result, Ok(Ok(()))) { tracing::warn!("owner refusal audit could not be written"); }
}

/// Channel refusals include a fixed reason and a masked principal, never card contents.
pub(crate) async fn channel(home: &std::path::Path, principal: &str, surface: &str,
    id: Option<&str>, reason: &'static str,
) {
    let id = id.and_then(|id| uuid::Uuid::parse_str(id).ok()).map(|id| id.to_string());
    let details = json!({"approval_id":id, "surface":surface, "reason":reason,
        "principal":duduclaw_auth::otp::mask_target(principal)});
    let refusal = !matches!(reason, "decided" | "edit_prompt" | "edit_submitted" | "edit_cancelled");
    let record_refusal = refusal && admit(&format!("{surface}:{principal}"));
    let home = home.to_path_buf();
    let result = tokio::task::spawn_blocking(move || {
        // Keep every transport outcome; the standard refusal event retains
        // its per-principal five-per-minute cap.
        let press = duduclaw_security::audit::try_append_audit_event(&home,
            &AuditEvent::new("approval_owner_press", "owner_confirm",
                if refusal { Severity::Warning } else { Severity::Info }, details.clone()));
        let refused = if record_refusal {
            duduclaw_security::audit::try_append_audit_event(&home,
                &AuditEvent::new("approval_owner_refused", "owner_confirm", Severity::Warning, details))
        } else { Ok(()) };
        press.and(refused)
    }).await;
    if !matches!(result, Ok(Ok(()))) { tracing::warn!("owner press audit could not be written"); }
}
