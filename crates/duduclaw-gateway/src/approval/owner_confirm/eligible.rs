use std::path::Path;

use duduclaw_auth::{AccessLevel, UserRole, UserStatus};
use duduclaw_knowledge::requester::RequesterIdentity;

use super::Category;
use super::super::{ApprovalRecord, ConversationAudience, DecisionContext, RequestKind,
    action_grant::ActionGrant};
use crate::google_workspace::drive_write_policy::{self, ApprovalMode};
use super::super::confirm_policy::{self, ConfirmMode};

/// Produced only after live identity and binding checks. This is not a stored
/// grant: decision and consumption must re-run eligibility.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OwnerProof {
    user_id: String,
    category: Category,
    pub(super) decision: Option<super::ledger::WebDecision>,
}

impl OwnerProof {
    pub(crate) fn user_id(&self) -> &str { &self.user_id }
    pub(crate) fn category(&self) -> Category { self.category }
}

/// Creation preflight; final record eligibility uses the same live policy.
pub(crate) fn owner_tool_enabled(home: &Path, agent: &str, tool: &str) -> bool {
    let Some(category) = super::category::category_for_tool(tool) else { return false; };
    let policy = confirm_policy::load(home);
    if policy.forbid_self_approval { return false; }
    if category == Category::DriveWrite {
        let Some(action) = drive_write_policy::action_for_tool(tool) else { return false; };
        let drive = drive_write_policy::load(home);
        // Preserve RM-131's independent member/two-person workflow and scope.
        drive.action_enabled(action) && drive.approval_for(action) == ApprovalMode::Member
    } else if category == Category::MailExternal {
        // Without verified recipients, either mail category may apply. A
        // stricter policy must close preflight, not be bypassed by the other
        // category's default. Final payload checks still select one category.
        [Category::MailExternal, Category::MailInternal].into_iter()
            .all(|category| policy.mode(agent, category) == ConfirmMode::Owner)
    } else {
        policy.mode(agent, category) == ConfirmMode::Owner
    }
}

/// Final bound arguments select the effective mail policy, including legacy
/// requester decisions. This predicate grants no execution/standing authority.
pub(crate) fn owner_payload_enabled(home: &Path, agent: &str, payload: &serde_json::Value) -> bool {
    let policy = confirm_policy::load(home);
    let Some(category) = super::category::category_for_payload(payload, &policy) else { return false; };
    if category == Category::DriveWrite {
        return payload["name"].as_str().is_some_and(|tool| owner_tool_enabled(home, agent, tool));
    }
    policy.mode(agent, category) == ConfirmMode::Owner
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

/// RM-143 receipts cannot acquire owner authority. Read only: never create or
/// migrate an approval database while checking eligibility. Missing/corrupt
/// receipt storage cannot prove that the card is outside RM-143.
fn outside_chat_admin(conn: &rusqlite::Connection, rec: &ApprovalRecord) -> Option<()> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM chat_admin_cards WHERE approval_id=?1 AND purpose='rm143')",
        [rec.id.as_str()], |row| row.get(0),
    ).ok()?;
    (!exists).then_some(())
}

pub(crate) fn eligible(home: &Path, rec: &ApprovalRecord) -> Option<OwnerProof> {
    let conn = crate::review_evidence::audience::readonly_db(&duduclaw_core::private_sqlite::approvals_db_path(&home)).ok()?;
    eligible_in_connection(home, &conn, rec)
}

pub(super) fn eligible_in_connection(home: &Path, conn: &rusqlite::Connection, rec: &ApprovalRecord) -> Option<OwnerProof> {
    if rec.request_kind != RequestKind::Approval
        || super::super::is_activation_record(rec)
        || crate::approval_notify::is_dashboard_only_kind(&rec.action_kind)
        || rec.action_kind == crate::isolation_background::PERSONAL_DELEGATION_KIND {
        return None;
    }
    let category = super::category(home, rec)?;
    let tool = rec.payload["name"].as_str()?;
    if !owner_payload_enabled(home, &rec.agent_id, &rec.payload) { return None; }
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
    outside_chat_admin(conn, rec)?;
    Some(OwnerProof { user_id, category, decision: None })
}
