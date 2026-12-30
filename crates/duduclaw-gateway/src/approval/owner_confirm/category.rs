use std::path::Path;
use serde_json::Value;
use super::super::{ApprovalRecord, confirm_policy::{self, ConfirmPolicy}};
use crate::google_workspace::drive_write_policy;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Category {
    MailExternal,
    MailInternal,
    ChatOnBehalf,
    DriveWrite,
    OdooMessage,
    OdooAccounting,
    ExternalApi,
    Delete,
    Purchase,
}

/// Normalize DNS names with the same IDNA implementation as URL hosts. Reject
/// URL syntax, IP literals and invalid labels rather than interpreting them.
pub(crate) fn normalize_domain(domain: &str) -> Option<String> {
    let domain = domain.trim_end_matches('.');
    if domain.is_empty() || domain.chars().any(|c| c.is_whitespace() || c.is_control()
        || matches!(c, '%' | '/' | '\\' | ':' | '@' | '[' | ']' | '?' | '#')) {
        return None;
    }
    let url::Host::Domain(host) = url::Host::parse(domain).ok()? else { return None; };
    let host = host.to_ascii_lowercase();
    if host.len() > 253 || host.split('.').any(|label| label.is_empty() || label.len() > 63
        || label.starts_with('-') || label.ends_with('-')
        || !label.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')) {
        return None;
    }
    Some(host)
}

fn internal_address(address: &str, domains: &[String]) -> bool {
    let address = address.trim();
    let Some((local, domain)) = address.split_once('@') else { return false; };
    if local.is_empty() || local.chars().any(|c| c.is_whitespace() || c.is_control()
        || matches!(c, '<' | '>' | ',' | ';' | ':' | '"' | '(' | ')')) {
        return false;
    }
    // Exact normalized host equality: a configured parent never admits its
    // subdomains, nor a suffix/prefix lookalike.
    normalize_domain(domain).is_some_and(|host| domains.iter().any(|allowed| allowed == &host))
}

pub(crate) fn category_for_payload(payload: &Value, policy: &ConfirmPolicy) -> Option<Category> {
    let tool = payload.get("name")?.as_str()?;
    if tool == "odoo_execute" {
        let args = &payload["arguments"];
        if let (Some(model), Some(method)) = (args["model"].as_str(), args["method"].as_str())
            && duduclaw_odoo::module_policy::HighRiskActionKind::classify(model, method).is_some()
        {
            return Some(Category::OdooAccounting);
        }
    }
    let base = category_for_tool(tool)?;
    if base != Category::MailExternal { return Some(base); }
    let args = &payload["arguments"];
    let internal = if tool == "gmail_send_draft" {
        // Gateway-derived mail: targets include To/Cc/Bcc, unlike draft tool
        // arguments or display-name headers. Missing snapshots stay external.
        args["recipients"].as_array().is_some_and(|entries| !entries.is_empty()
            && entries.iter().all(|entry| entry.as_str().and_then(|target| target.strip_prefix("mail:"))
                .is_some_and(|address| internal_address(address, &policy.internal_domains))))
    } else {
        let mut count = 0;
        let valid = ["to", "cc", "bcc"].into_iter().all(|field| {
            let Some(value) = args.get(field) else { return field != "to"; };
            let Some(value) = value.as_str() else { return false; };
            if value.is_empty() { return field != "to"; }
            value.split([',', ';']).all(|address| {
                count += 1;
                internal_address(address, &policy.internal_domains)
            })
        });
        valid && count > 0
    };
    Some(if internal { Category::MailInternal } else { Category::MailExternal })
}

/// Exact action/tool pairs only. Unknown tools never acquire owner authority.
pub(crate) fn category(home: &Path, rec: &ApprovalRecord) -> Option<Category> {
    if !matches!(rec.action_kind.as_str(), "bound_action" | "mcp_call") { return None; }
    category_for_payload(&rec.payload, &confirm_policy::load(home))
}

pub(super) fn category_for_tool(tool: &str) -> Option<Category> {
    Some(match tool {
        "mail_send" | "gmail_send_draft" => Category::MailExternal,
        "google_chat_send" => Category::ChatOnBehalf,
        "odoo_message_send" => Category::OdooMessage,
        // Accounting workflows share the approver-only confirmation category.
        "odoo_sale_confirm" | "odoo_account_move_state" | "odoo_account_payment_register"
        | "odoo_account_reconcile" => Category::OdooAccounting,
        tool if drive_write_policy::action_for_tool(tool).is_some() => Category::DriveWrite,
        tool => match duduclaw_core::effect_of_builtin(tool)? {
            duduclaw_core::ToolEffect::Delete => Category::Delete,
            duduclaw_core::ToolEffect::Purchase => Category::Purchase,
            _ => return None,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use crate::approval::owner_confirm::{owner_payload_enabled, owner_tool_enabled};

    fn classify(tool: &str, args: Value, domains: &[&str]) -> Category {
        let table: toml::Value = format!("internal_domains={}", json!(domains)).parse().unwrap();
        let policy = confirm_policy::parse(Some(&table)).unwrap();
        category_for_payload(&json!({"name":tool,"arguments":args}), &policy).unwrap()
    }

    #[test]
    fn subdomain_is_not_internal() {
        for host in ["sub.example.com", "evil-example.com", "example.com.evil", "notexample.com"] {
            assert_eq!(classify("mail_send", json!({"to":format!("a@{host}")}), &["example.com"]), Category::MailExternal);
        }
        assert_eq!(classify("mail_send", json!({"to":"a@sub.example.com"}), &["sub.example.com"]), Category::MailInternal);
    }

    #[test]
    fn mixed_recipients_external() {
        for field in ["to", "cc", "bcc"] {
            let mut args = json!({"to":"a@example.com"});
            args[field] = json!("a@example.com,b@external.test");
            assert_eq!(classify("mail_send", args, &["example.com"]), Category::MailExternal);
        }
        assert_eq!(classify("gmail_send_draft", json!({"to":"a@example.com",
            "recipients":["mail:a@example.com","mail:hidden@external.test"]}), &["example.com"]), Category::MailExternal);
    }

    #[test]
    fn case_and_trailing_dot_normalized() {
        for tool in ["mail_send", "gmail_send_draft"] {
            assert_eq!(classify(tool, json!({"to":"A@EXAMPLE.COM.",
                "cc":"b@example.com", "bcc":"c@Example.Com.",
                "recipients":["mail:A@EXAMPLE.COM.","mail:b@example.com","mail:c@Example.Com."]}),
                &["ExAmPlE.CoM."]), Category::MailInternal);
        }
        assert_eq!(classify("mail_send", json!({"to":"a@bücher.example"}),
            &["XN--BCHER-KVA.EXAMPLE."]), Category::MailInternal);
        assert_eq!(classify("gmail_send_draft", json!({"recipients":["mail:a@xn--bcher-kva.example"]}),
            &["BÜCHER.example."]), Category::MailInternal);
    }

    #[test]
    fn empty_or_malformed_targets_external() {
        for args in [json!({}), json!({"to":""}), json!({"to":[]}),
            json!({"to":"a@example.com","cc":null}), json!({"to":"a@example.com","bcc":1}),
            json!({"to":"a@example.com,"}), json!({"to":"a@@example.com"}),
            json!({"to":"a@example.com/evil"}), json!({"to":"a@evil.test@example.com"}),
            json!({"to":"Name <a@example.com>"})] {
            assert_eq!(classify("mail_send", args, &["example.com"]), Category::MailExternal);
        }
        for args in [json!({"to":"a@example.com"}), json!({"recipients":[]}),
            json!({"recipients":["mail:a@example.com",null]})] {
            assert_eq!(classify("gmail_send_draft", args, &["example.com"]), Category::MailExternal);
        }
        assert_eq!(classify("mail_send", json!({"to":"a@example.com"}), &[]), Category::MailExternal);
    }

    #[test]
    fn classification_selects_company_and_agent_policy_fail_closed() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("config.toml");
        let internal = json!({"name":"mail_send","arguments":{"to":"a@example.com"}});
        let external = json!({"name":"mail_send","arguments":{"to":"a@outside.test"}});
        for (inside, outside) in [("owner", "approver"), ("approver", "owner")] {
            std::fs::write(&path, format!("[approval.confirm_policy]\ninternal_domains=['example.com']\nmail_internal='{inside}'\nmail_external='{outside}'\n[approval.confirm_policy.agents.bob]\nmail_internal='approver'\nmail_external='approver'\n")).unwrap();
            assert!(!owner_tool_enabled(home.path(), "alice", "mail_send"));
            assert_eq!(owner_payload_enabled(home.path(), "alice", &internal), inside == "owner");
            assert_eq!(owner_payload_enabled(home.path(), "alice", &external), outside == "owner");
            assert!(!owner_payload_enabled(home.path(), "bob", &internal));
            assert!(!owner_payload_enabled(home.path(), "bob", &external));
        }
        for raw in ["[broken", "[approval.confirm_policy]\ninternal_domains=['*.example.com']"] {
            std::fs::write(&path, raw).unwrap();
            assert!(!owner_payload_enabled(home.path(), "alice", &internal));
            assert!(!owner_payload_enabled(home.path(), "alice", &external));
        }
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(!owner_payload_enabled(home.path(), "alice", &internal));
        let policy = confirm_policy::load(home.path());
        assert_eq!(category_for_payload(&internal, &policy), Some(Category::MailExternal));
    }

    #[test]
    fn mail_effects_and_confirmation_defaults_preserved() {
        let home = tempfile::tempdir().unwrap();
        for tool in ["mail_send", "gmail_send_draft"] {
            assert_eq!(duduclaw_core::effect_of_builtin(tool), Some(duduclaw_core::ToolEffect::Send));
            assert!(owner_payload_enabled(home.path(), "alice", &json!({"name":tool,"arguments":{}})));
        }
        for domain in ["*.example.com", ".example.com", "example..com", "example.com:443",
            "https://example.com", "127.0.0.1", "[::1]", "example%2ecom", "-example.com"] {
            assert!(normalize_domain(domain).is_none(), "{domain}");
        }
    }
}
