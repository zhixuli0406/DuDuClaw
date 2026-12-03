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
    let is_odoo = matches!(rec.payload["name"].as_str(), Some(
        "odoo_create" | "odoo_write" | "odoo_execute" | "odoo_message_send"
        | "odoo_note_post" | "odoo_activity_create" | "odoo_attachment_add"
        | "odoo_crm_create_lead" | "odoo_crm_update_stage" | "odoo_sale_create_quotation"
        | "odoo_sale_confirm"));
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
        Some(owner_confirm::Category::OdooMessage) => (),
        Some(owner_confirm::Category::ExternalApi | owner_confirm::Category::Delete
            | owner_confirm::Category::Purchase) | None => (),
    }
    if is_odoo {
        let content = &rec.payload["odoo_display"];
        display["model"] = json!(safe(&json!(content["model"].as_str().unwrap_or("（資料表名稱無法取得）"))));
        display["records"] = json!(content["records"].as_array().into_iter().flatten().take(50)
            .filter_map(Value::as_str).map(|name| safe(&json!(name))).collect::<Vec<_>>());
        display["fields"] = json!(content["fields"].as_array().into_iter().flatten().take(100).map(|field| {
            json!({"label":safe(&json!(field["label"].as_str().unwrap_or("（欄位名稱無法取得）"))),
                "value":safe(&json!(field["value"].as_str().unwrap_or("（內容無法預覽）")))})
        }).collect::<Vec<_>>());
        if !content.is_object() {
            // Older and immutable workflow cards have no host-built snapshot.
            // Show placeholders for their fields, never raw keys or command JSON.
            display["fields"] = json!(args["values"].as_object().into_iter().flat_map(|values| values.values())
                .take(100).map(|_| json!({"label":"（欄位名稱無法取得）", "value":"（內容無法預覽）"}))
                .collect::<Vec<_>>());
            let mut ids: Vec<i64> = args["ids"].as_array().into_iter().flatten()
                .filter_map(Value::as_i64).filter(|id| *id > 0).take(50).collect();
            for key in ["res_id", "id"] {
                if let Some(id) = args[key].as_i64().filter(|id| *id > 0) { ids.push(id); }
            }
            display["records"] = json!(ids.into_iter().take(50)
                .map(|id| format!("編號 {id} 的紀錄")).collect::<Vec<_>>());
        }
    }
    let summary = if is_odoo { "請確認 Odoo 資料變更" } else { &rec.summary };
    json!({"id":rec.id.as_str(), "agent_id":safe(&json!(rec.agent_id)),
        "summary":safe(&json!(summary)), "status":rec.status.as_str(),
        "expires_at":rec.deadline_rfc3339(), "display":display,
        "answer":rec.answer.as_ref().map(safe), "digest":decision_digest_at(home, rec)})
}
