//! Owner-facing data only; callers must establish live owner eligibility first.
use std::path::Path;
use serde_json::{Value, json};
use crate::approval::{ApprovalRecord, decision_digest_at, owner_confirm};

/// Explicit, sanitized projection only. Never serialize execution bindings,
/// channel identities, source receipts, grants, or the unrestricted payload.
pub(crate) fn project(home: &Path, rec: &ApprovalRecord) -> Value {
    use crate::google_workspace::native_confirmation::{body_preview, card_field};
    let safe = card_field;
    let args = &rec.payload["arguments"];
    let mut display = json!({});
    match owner_confirm::category(home, rec) {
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

    fn home() -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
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
