use super::super::ApprovalRecord;
use crate::google_workspace::drive_write_policy;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Category {
    MailExternal,
    MailInternal,
    ChatOnBehalf,
    DriveWrite,
    OdooMessage,
    ExternalApi,
    Delete,
    Purchase,
}

/// Exact action/tool pairs only. Until the policy/domain packages are wired,
/// internal_domains is empty and all mail is external. There is no external-API
/// effect in the current catalog: unknown tools stay unclassified, never owner.
pub(crate) fn category(rec: &ApprovalRecord) -> Option<Category> {
    if !matches!(rec.action_kind.as_str(), "bound_action" | "mcp_call") {
        return None;
    }
    category_for_tool(rec.payload.get("name")?.as_str()?)
}

pub(super) fn category_for_tool(tool: &str) -> Option<Category> {
    Some(match tool {
        "mail_send" | "gmail_send_draft" => Category::MailExternal,
        "google_chat_send" => Category::ChatOnBehalf,
        "odoo_message_send" => Category::OdooMessage,
        tool if drive_write_policy::action_for_tool(tool).is_some() => Category::DriveWrite,
        tool => match duduclaw_core::effect_of_builtin(tool)? {
            duduclaw_core::ToolEffect::Delete => Category::Delete,
            duduclaw_core::ToolEffect::Purchase => Category::Purchase,
            _ => return None,
        },
    })
}
