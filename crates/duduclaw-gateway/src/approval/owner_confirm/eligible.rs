use std::path::Path;

use duduclaw_auth::{AccessLevel, UserRole, UserStatus};
use duduclaw_knowledge::requester::RequesterIdentity;

use super::{category, Category};
use super::super::{ApprovalRecord, ConversationAudience, DecisionContext, RequestKind,
    action_grant::ActionGrant};
use crate::google_workspace::drive_write_policy::{self, ApprovalMode};

/// Produced only after live identity and binding checks. This is not a stored
/// grant: decision and consumption must re-run eligibility.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OwnerProof {
    user_id: String,
    category: Category,
}

impl OwnerProof {
    pub(crate) fn user_id(&self) -> &str { &self.user_id }
    pub(crate) fn category(&self) -> Category { self.category }
}

/// Shared with the legacy requester-mail route. Never resolve display names,
/// model claims or unverified channel links as human authority.
pub(crate) fn requester_user(home: &Path, context: &DecisionContext, agent: &str) -> Option<String> {
    context.validate().ok()?;
    if !matches!(context.channel.as_str(), "telegram" | "line" | "discord" | "slack"
        | "whatsapp" | "feishu" | "googlechat" | "teams" | "wecom" | "dingtalk" | "webchat") {
        return None;
    }
    let db = crate::decision_notify::open_user_db_read_only(home).ok()??;
    let uid = if context.channel == "webchat" {
        context.principal_id.clone()
    } else {
        crate::googlechat_identity::verified_user_id(home, &db, &context.channel, &context.principal_id).ok()??
    };
    let user = db.get_user(&uid).ok()??;
    if user.status != UserStatus::Active
        || (crate::machine_employee::restriction_known(home, agent)? && user.role != UserRole::Admin) {
        return None;
    }
    if user.role != UserRole::Admin
        && !db.check_agent_access(&uid, agent).ok()?.is_some_and(|level| level.at_least(AccessLevel::Operator)) {
        return None;
    }
    Some(uid)
}

/// Only a genuinely absent file uses the owner-selected factory defaults.
/// Dangling symlinks, unreadable files and malformed sections deny.
fn config(home: &Path) -> Option<toml::Table> {
    let path = home.join("config.toml");
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound
            && std::fs::symlink_metadata(&path)
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) => return Some(toml::Table::new()),
        Err(_) => return None,
    };
    raw.parse().ok()
}

/// P1 uses fixed defaults. P12 replaces this adapter with the validated policy
/// table. A present table must not silently fall back to wider factory values.
fn owner_policy(home: &Path, category: Category, tool: &str) -> Option<()> {
    let config = config(home)?;
    if let Some(approval) = config.get("approval") {
        let approval = approval.as_table()?;
        if approval.get("forbid_self_approval").map(|v| v.as_bool()).unwrap_or(Some(false))?
            || approval.contains_key("confirm_policy") {
            return None;
        }
    }
    let mail_enabled = match config.get("security") {
        None => true,
        Some(security) => security.as_table()?.get("mail_requester_approval")
            .map(|v| v.as_bool()).unwrap_or(Some(true))?,
    };
    match category {
        Category::MailExternal | Category::MailInternal => mail_enabled.then_some(()),
        Category::ChatOnBehalf | Category::OdooMessage => Some(()),
        Category::DriveWrite => {
            let action = drive_write_policy::action_for_tool(tool)?;
            let policy = drive_write_policy::load(home);
            // Do not turn the existing two-person workflow into one-person approval.
            (policy.action_enabled(action) && policy.approval_for(action) == ApprovalMode::Member)
                .then_some(())
        }
        Category::ExternalApi | Category::Delete | Category::Purchase => None,
    }
}

/// Creation preflight; final record eligibility is checked before insertion.
pub(crate) fn owner_tool_enabled(home: &Path, tool: &str) -> bool {
    super::category::category_for_tool(tool)
        .and_then(|category| owner_policy(home, category, tool)).is_some()
}

/// RM-143 receipts cannot acquire owner authority. Read only: never create or
/// migrate an approval database while checking eligibility. Missing/corrupt
/// receipt storage cannot prove that the card is outside RM-143.
fn outside_chat_admin(home: &Path, rec: &ApprovalRecord) -> Option<()> {
    let conn = rusqlite::Connection::open_with_flags(home.join("approvals.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM chat_admin_cards WHERE approval_id=?1 AND purpose='rm143')",
        [rec.id.as_str()], |row| row.get(0),
    ).ok()?;
    (!exists).then_some(())
}

pub(crate) fn eligible(home: &Path, rec: &ApprovalRecord) -> Option<OwnerProof> {
    if rec.request_kind != RequestKind::Approval
        || crate::approval_notify::is_dashboard_only_kind(&rec.action_kind)
        || rec.action_kind == crate::isolation_background::PERSONAL_DELEGATION_KIND {
        return None;
    }
    let category = category(rec)?;
    let tool = rec.payload["name"].as_str()?;
    owner_policy(home, category, tool)?;
    let binding = rec.binding.as_ref()?;
    if !matches!(binding.run_origin_kind.as_str(), "ingress" | "scheduled")
        || binding.actor_principal != rec.agent_id || binding.resume_handler != "live_only_v1"
        || !rec.payload["arguments"].is_object()
        || !ActionGrant::build(&rec.agent_id, tool, &rec.payload)
            .matches_stored(&rec.payload["action_grant"]) {
        return None;
    }
    binding.validate(&rec.payload).ok()?;
    if super::super::policy_revision(home, &rec.agent_id).ok().as_deref()
        != Some(binding.policy_revision.as_str()) {
        return None;
    }
    let user_id = requester_user(home, &binding.decision_context, &rec.agent_id)?;
    let principal = duduclaw_core::HumanPrincipal::user(&user_id)?;
    if rec.on_behalf_of.as_deref() != Some(principal.to_string().as_str()) { return None; }
    if binding.run_origin_kind == "scheduled" {
        let source = crate::execution_source::source_for_approval(home, rec)?;
        if source.owner_user_id != user_id { return None; }
    }
    if binding.run_origin_kind == "ingress" {
        if binding.conversation_audience != ConversationAudience::Private { return None; }
        if binding.decision_context.channel == "webchat" {
            // A linked widget visitor cannot become a dashboard user just by
            // carrying that user's id or a Private audience in the binding.
            match crate::knowledge::turn_requesters::lookup(&rec.agent_id, &binding.run_id)? {
                RequesterIdentity::DashboardUser { user_id: registered } if registered == user_id => (),
                _ => return None,
            }
        }
    }
    // Existing Google member cards retain their account/snapshot checks.
    if crate::google_identity::member_card::is_member_card(rec)
        && !crate::google_identity::member_card::eligible(home, rec) {
        return None;
    }
    outside_chat_admin(home, rec)?;
    Some(OwnerProof { user_id, category })
}
