//! Owner-facing data only; callers must establish live owner eligibility first.
use std::path::Path;
use serde_json::{Value, json};
use crate::approval::{ApprovalRecord, decision_digest_at, owner_confirm};

/// Explicit, sanitized projection only. Never serialize execution bindings,
/// channel identities, source receipts, grants, or the unrestricted payload.
pub(crate) fn project(home: &Path, rec: &ApprovalRecord) -> Value {
    use owner_confirm::ledger::escape;
    let safe = |value: &Value| {
        let value = duduclaw_security::credential_protection::sanitize_output_value(value.clone());
        let text = value.as_str().map(str::to_owned).unwrap_or_else(|| value.to_string());
        escape(&duduclaw_core::truncate_bytes(&text.replace(['\r', '\n'], " "), 2000))
    };
    let args = &rec.payload["arguments"];
    let mut display = json!({});
    match owner_confirm::category(home, rec) {
        Some(owner_confirm::Category::MailExternal | owner_confirm::Category::MailInternal) => {
            for key in ["account", "from", "to", "cc", "bcc", "subject", "body_preview"] {
                if let Some(value) = args.get(key) { display[key] = json!(safe(value)); }
            }
            if let Some(attachments) = args["attachments"].as_array() {
                display["attachments"] = json!(attachments.iter().filter_map(|attachment| {
                    let name = attachment.get("filename").or_else(|| attachment.get("name"))?.as_str()?;
                    Some(json!({"name":safe(&json!(name)), "size":attachment.get("size").and_then(Value::as_u64)}))
                }).collect::<Vec<_>>());
            }
            if let Some(body) = args["body"].as_str() {
                display["body_preview"] = json!(safe(&json!(crate::google_workspace::native_confirmation::body_preview(body))));
            }
        }
        Some(owner_confirm::Category::ChatOnBehalf) => {
            let value = crate::google_identity::chat_send::confirmation_display(rec);
            if let Some(fields) = value.as_object() {
                for (key, value) in fields { display[key] = json!(safe(value)); }
            }
        }
        Some(owner_confirm::Category::DriveWrite) => {
            let value = crate::google_identity::drive_write::approval::confirmation_display(rec);
            if let Some(fields) = value.as_object() {
                for (key, value) in fields { display[key] = json!(safe(value)); }
            }
        }
        // Detailed Odoo labels/relations are projected by the follow-up card
        // package. Keep the gateway-created summary, never expose raw RPC data.
        Some(owner_confirm::Category::OdooMessage) => (),
        Some(owner_confirm::Category::ExternalApi | owner_confirm::Category::Delete
            | owner_confirm::Category::Purchase) | None => (),
    }
    json!({"id":rec.id.as_str(), "agent_id":safe(&json!(rec.agent_id)),
        "summary":safe(&json!(rec.summary)), "status":rec.status.as_str(),
        "expires_at":rec.deadline_rfc3339(), "display":display,
        "answer":rec.answer.as_ref().map(safe), "digest":decision_digest_at(home, rec)})
}
