//! Owner-facing data only; callers must establish live owner eligibility first.
use std::path::Path;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use crate::approval::{ApprovalRecord, decision_digest_at, owner_confirm};

#[derive(Deserialize, Serialize)]
struct OdooApprovalField {
    label: String,
    value: String,
}

#[derive(Deserialize, Serialize)]
struct OdooApprovalLine {
    account: String,
    label: String,
    debit: String,
    credit: String,
}

#[derive(Deserialize, Serialize)]
struct OdooAccountingApprovalDisplay {
    model: String,
    action_label: String,
    records: Vec<String>,
    partner: Option<String>,
    currency: Option<String>,
    total_amount: Option<String>,
    writeoff_account: Option<String>,
    writeoff_amount: Option<String>,
    lines_preview: Option<Vec<OdooApprovalLine>>,
    fields: Vec<OdooApprovalField>,
}

fn accounting_display(content: &Value, safe: impl Fn(&Value) -> String) -> Option<Value> {
    let mut card: OdooAccountingApprovalDisplay = serde_json::from_value(content.clone()).ok()?;
    let clean = |text: &mut String| *text = safe(&json!(text));
    clean(&mut card.model);
    clean(&mut card.action_label);
    card.records.truncate(50);
    for record in &mut card.records { clean(record); }
    for value in [&mut card.partner, &mut card.currency, &mut card.total_amount,
        &mut card.writeoff_account, &mut card.writeoff_amount].into_iter().flatten() {
        clean(value);
    }
    if let Some(lines) = &mut card.lines_preview {
        lines.truncate(50);
        for line in lines {
            for value in [&mut line.account, &mut line.label, &mut line.debit, &mut line.credit] {
                clean(value);
            }
        }
    }
    card.fields.truncate(100);
    for field in &mut card.fields { clean(&mut field.label); clean(&mut field.value); }
    let mut display = serde_json::to_value(card).ok()?;
    display.as_object_mut()?.retain(|_, value| !value.is_null());
    Some(display)
}

/// Explicit, sanitized projection only. Never serialize execution bindings,
/// channel identities, source receipts, grants, or the unrestricted payload.
pub(crate) fn project(home: &Path, rec: &ApprovalRecord) -> Value {
    use crate::google_workspace::native_confirmation::{body_preview, card_field};
    let safe = |value: &Value| card_field(&crate::approval::masked_approval_value(value));
    let args = &rec.payload["arguments"];
    let mut display = json!({});
    let category = owner_confirm::category(home, rec);
    let accounting = category == Some(owner_confirm::Category::OdooAccounting);
    let is_odoo = accounting || matches!(rec.payload["name"].as_str(), Some(
        "odoo_create" | "odoo_write" | "odoo_execute" | "odoo_message_send"
        | "odoo_note_post" | "odoo_activity_create" | "odoo_attachment_add"
        | "odoo_account_move_draft_create"
        | "odoo_account_move_draft_update"
        | "odoo_account_payment_create_draft"
        | "odoo_account_journal_entry_create"
        | "odoo_crm_create_lead" | "odoo_crm_update_stage" | "odoo_sale_create_quotation"
        | "odoo_sale_confirm"));
    match category {
        Some(owner_confirm::Category::MailExternal | owner_confirm::Category::MailInternal) => {
            for key in ["account", "from", "to", "cc", "bcc", "subject"] {
                if let Some(value) = args.get(key) { display[key] = json!(safe(value)); }
            }
            if let Some(attachments) = args["attachments"].as_array() {
                display["attachments"] = json!(attachments.iter().filter_map(|attachment| {
                    let name = attachment.get("filename").or_else(|| attachment.get("name"))?.as_str()?;
                    Some(json!({"name":safe(&json!(name)), "size":attachment.get("size").and_then(Value::as_u64)}))
                }).collect::<Vec<_>>());
            }
            if let Some(body) = args["body"].as_str().or_else(|| args["body_preview"].as_str()) {
                display["body_preview"] = json!(safe(&json!(body_preview(body))));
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
        Some(owner_confirm::Category::OdooMessage | owner_confirm::Category::OdooAccounting) => (),
        Some(owner_confirm::Category::ExternalApi | owner_confirm::Category::Delete
            | owner_confirm::Category::Purchase) | None => (),
    }
    if accounting && let Some(card) = accounting_display(&rec.payload["odoo_display"], safe) {
        display = card;
    } else if is_odoo {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::google_workspace::native_confirmation;

    fn record(tool: &str, arguments: Value) -> ApprovalRecord {
        serde_json::from_value(json!({
            "id":uuid::Uuid::new_v4().to_string(), "agent_id":"alice", "action_kind":"bound_action",
            "summary":"確認操作", "payload":{"name":tool, "arguments":arguments}, "status":"pending",
            "created_at":chrono::Utc::now().to_rfc3339(), "ttl_seconds":300,
            "decided_at":null, "decided_by":null,
        })).unwrap()
    }

    #[tokio::test]
    async fn odoo_review_is_bound_to_arguments_snapshot_and_single_consumption() {
        use crate::approval::{ApprovalBroker, ApprovalStatus, ApprovalStore, action_grant::*};
        let broker = ApprovalBroker::new(std::sync::Arc::new(ApprovalStore::open_in_memory().unwrap()));
        let tool = "odoo_execute";
        let mut payload = json!({"name":tool, "arguments":{"model":"account.move","method":"action_post","ids":"[12]"},
            "odoo_reviewed_state":"reviewed",
            "odoo_display":{"model":"Journal entry","action_label":"Post","records":["INV/12"],
                "currency":"TWD","total_amount":"120","fields":[],"lines_preview":[
                    {"account":"4000","label":"Revenue","debit":"0","credit":"120"}
                ]}});
        let grant = ActionGrant::build("alice", tool, &payload);
        payload[ACTION_GRANT_KEY] = grant.to_json();
        let id = broker.request("alice", "mcp_call", "Odoo approval", payload.clone(), 60).await.unwrap();
        broker.decide(&id, true, "dashboard:reviewer").await.unwrap();
        let rec = broker.get(&id).await.unwrap().unwrap();
        let home = home();
        let card = project(home.path(), &rec);
        assert_eq!(card["display"]["action_label"], "Post");
        assert_eq!(card["display"]["lines_preview"][0]["credit"], "120");
        assert!(card.get("odoo_reviewed_state").is_none());
        payload["arguments"]["ids"] = json!("[13]");
        let other = ActionGrant::build("alice", tool, &payload);
        assert!(verify_and_consume_odoo_review(&broker, &id, &other, "reviewed").await.is_err());
        assert!(verify_and_consume_odoo_review(&broker, &id, &grant, "changed").await.is_err());
        verify_and_consume_odoo_review(&broker, &id, &grant, "reviewed").await.unwrap();
        assert_eq!(broker.get(&id).await.unwrap().unwrap().status, ApprovalStatus::Invalidated);
        assert!(verify_and_consume_odoo_review(&broker, &id, &grant, "reviewed").await.is_err());
    }

    #[test]
    fn accounting_payment_card_projects_only_reviewed_display_fields() {
        let home = home();
        let mut record = record("odoo_account_payment_register",
            json!({"move_ids":[12],"amount":120,"idempotency_key":"fixture-key"}));
        record.payload["odoo_display"] = json!({
            "model":"Invoice payment", "action_label":"register_payment", "records":["INV/12"],
            "currency":"TWD", "total_amount":"120", "writeoff_account":"Bank fees",
            "writeoff_amount":"10", "fields":[]
        });
        let card = project(home.path(), &record);
        assert_eq!(card["display"]["action_label"], "register_payment");
        assert_eq!(card["display"]["writeoff_account"], "Bank fees");
        assert_eq!(card["display"]["writeoff_amount"], "10");
        assert!(card["display"].get("idempotency_key").is_none());
    }

    fn home() -> crate::fs_safe::GatewayTestHome {
        let home = crate::fs_safe::gateway_private_test_home();
        std::fs::write(home.path().join("config.toml"), "").unwrap();
        home
    }

    #[test]
    fn html_body_rendered_as_text() {
        let home = home();
        for tool in ["mail_send", "gmail_send_draft"] {
            for field in ["body", "body_preview"] {
                let mut args = json!({"to":["a@example.com", "b@example.com"]});
                args[field] = json!("<p>你好&nbsp;<b>同仁</b> &amp; 謝謝</p>");
                let card = project(home.path(), &record(tool, args));
                assert_eq!(card["display"]["body_preview"], "你好 同仁 &amp; 謝謝");
                assert_eq!(card["display"]["to"], "a@example.com；b@example.com");
            }
        }
        let text = native_confirmation::card("gmail_send_draft", &json!({
            "body_preview":"<p>你好<b>同仁</b></p>",
            "attachments":[{"filename":"報告.pdf", "size":42}],
        })).unwrap();
        assert!(text.contains("你好同仁"));
        assert!(text.contains("報告.pdf") && text.contains("42"));
        assert!(!text.contains(['<', '>', '{', '}']));
    }

    #[test]
    fn card_fields_escaped_and_bounded() {
        let home = home();
        let hostile = format!("<>&\"'\n{}", "中🙂&".repeat(3000));
        let mut mail = record("mail_send", json!({"subject":hostile, "body":hostile,
            "attachments":[{"filename":hostile,"size":42}]}));
        mail.summary = hostile.clone();
        mail.agent_id = hostile.clone();
        let projected = project(home.path(), &mail);
        for value in [&projected["summary"], &projected["agent_id"], &projected["display"]["subject"],
            &projected["display"]["body_preview"], &projected["display"]["attachments"][0]["name"]] {
            let text = value.as_str().unwrap();
            assert!(text.len() <= 2000);
            assert!(!text.contains(['<', '>', '\n', '\r', '"', '\'']));
        }
        assert!(projected["display"]["subject"].as_str().unwrap().starts_with("&lt;&gt;&amp;&quot;&#39;"));
        let chat = project(home.path(), &record("google_chat_send", json!({
            "space":hostile, "thread":hostile, "text":hostile,
        })));
        for field in ["space", "thread", "text_display"] {
            let text = chat["display"][field].as_str().unwrap();
            assert!(text.len() <= 2000);
            assert!(!text.contains(['<', '>', '\n', '\r']));
        }
        let text = native_confirmation::card("gmail_send_draft", &json!({"subject":"&".repeat(5000)})).unwrap();
        assert!(text.lines().last().unwrap().len() <= 2000 + "主旨: ".len());
        assert!(native_confirmation::body_preview(&"中🙂".repeat(3000)).len() <= 2000);
    }

    #[test]
    fn bidi_controls_visible() {
        let home = home();
        let controls = "\u{61c}\u{200e}\u{200f}\u{202a}\u{202b}\u{202c}\u{202d}\u{202e}\u{2066}\u{2067}\u{2068}\u{2069}";
        let mail = project(home.path(), &record("mail_send", json!({"subject":controls, "body":controls})));
        let chat = project(home.path(), &record("google_chat_send", json!({"text":controls})));
        let native = native_confirmation::card("gmail_send_draft", &json!({"subject":controls})).unwrap();
        for text in [mail["display"]["subject"].as_str().unwrap(), mail["display"]["body_preview"].as_str().unwrap(),
            chat["display"]["text_display"].as_str().unwrap(), native.as_str()] {
            for ch in controls.chars() {
                assert!(!text.contains(ch));
                assert!(text.contains(&format!("\\u{{{:x}}}", ch as u32)));
            }
        }
    }
}
