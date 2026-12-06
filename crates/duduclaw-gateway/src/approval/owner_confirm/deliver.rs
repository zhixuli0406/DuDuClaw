//! Owner cards are private, proof-addressed deliveries, never approver fan-out.
use std::path::Path;
use chrono::Utc;
use duduclaw_auth::otp::ChatApprovalProof;
use serde_json::json;
use crate::approval::{ApprovalBroker, ApprovalRecord, ApprovalStatus, ApprovalStore,
    ConversationAudience, TrustedReplyTarget, chat_admin::{card, receipts, deliver::{Target, Sender, transport::Network}}};

pub(crate) const GROUP_NOTICE: &str = "有一則確認在等你，請到私訊或網頁處理";

#[derive(Default, Debug)]
pub(crate) struct DeliveryResult {
    pub(crate) first: Option<(String, String)>,
    pub(crate) failure: Option<&'static str>,
}

struct Plan {
    owner: String,
    targets: Vec<Target>,
    card: card::ChatCard,
    digest: String,
    valid_until: String,
}

fn private_proof(proof: &ChatApprovalProof) -> bool {
    if proof.proof_id.as_deref().is_none_or(str::is_empty) { return false; }
    match proof.channel.as_str() {
        "telegram" => proof.proof_dm == proof.channel_user_id
            && proof.proof_dm.parse::<i64>().is_ok_and(|id| id > 0)
            && !crate::channel_decision_route::TELEGRAM_SHARED_SENDER_IDS.iter()
                .any(|id| id.to_string() == proof.channel_user_id),
        // The handshake recorded an authenticated DIRECT_MESSAGE event. A
        // space name by itself (or an administrator-entered link) is no proof.
        "googlechat" => crate::knowledge::add_source_chat::private_destination("googlechat", &proof.proof_dm)
            && crate::googlechat_identity::normalize_user_id(&proof.channel_user_id).is_some(),
        _ => false,
    }
}

fn targets(home: &Path, rec: &ApprovalRecord, owner: &str) -> Result<Vec<Target>, &'static str> {
    let db = crate::decision_notify::open_user_db_read_only(home).ok().flatten().ok_or("identity_unavailable")?;
    let live = db.live_user_context(owner).ok().flatten().ok_or("identity_unavailable")?;
    if live.must_change_password || owner == "system" { return Err("identity_unavailable"); }
    let proofs = db.approval_proofs(owner).map_err(|_| "proof_unavailable")?;
    let mut targets = Vec::new();
    for proof in proofs.into_iter().filter(private_proof) {
        // Resolve only this proof's exact configured account, never display names
        // or another employee's token cascade.
        let agent = if proof.proof_account == proof.channel { None } else {
            let (channel, agent) = proof.proof_account.split_once(':').ok_or("account_unavailable")?;
            if channel != proof.channel || !duduclaw_core::is_valid_agent_id(agent) { return Err("account_unavailable"); }
            Some(agent.to_owned())
        };
        let agents: Vec<_> = agent.iter().cloned().collect();
        let accounts = match crate::chat_link_intercept::configured_accounts(home, &proof.channel, &agents) {
            Ok(accounts) => accounts,
            Err(crate::chat_link_intercept::NO_CONFIGURED_ACCOUNTS) => continue,
            Err(_) => return Err("account_unavailable"),
        };
        if !accounts.iter().any(|a| a.account == proof.proof_account && a.agent_id == agent) { continue; }
        if crate::googlechat_identity::verified_user_id(home, &db, &proof.channel, &proof.channel_user_id)
            .ok().flatten().as_deref() != Some(owner) { return Err("identity_conflict"); }
        targets.push(Target { user_id: owner.into(), proof, agent });
    }
    let binding = rec.binding.as_ref().ok_or("binding_unavailable")?;
    let context = &binding.decision_context;
    if binding.run_origin_kind == "ingress" {
        let same = |t: &Target| t.proof.channel == context.channel
            && t.proof.proof_account == context.account_id && t.proof.proof_dm == context.conversation_id
            && t.proof.channel_user_id == context.principal_id;
        if targets.iter().any(same) { targets.retain(same); }
    }
    Ok(targets)
}

/// Recheck the exact currently proven user, bot account and private destination.
pub(in crate::approval) fn receipt_identity(home: &Path, rec: &ApprovalRecord, receipt: &receipts::Receipt) -> bool {
    targets(home, rec, &receipt.user_id).is_ok_and(|targets| targets.iter().any(|target|
        receipts::matches_proof(receipt, &target.proof)))
}

/// Only the receipt-bound press handler may replace a retired snapshot.
pub(super) async fn resend(home: &Path, broker: &ApprovalBroker, rec: &ApprovalRecord,
    receipt: &receipts::Receipt,
) -> bool {
    let lock = crate::approval::decision_service::decision_lock(&format!("owner-delivery:{}", rec.id));
    let _guard = lock.lock().await;
    let result = match prepare(home, rec) {
        Ok(mut plan) => {
            plan.targets.retain(|t| t.user_id == receipt.user_id && t.proof.channel == receipt.channel
                && t.proof.proof_account == receipt.account && t.proof.proof_dm == receipt.dm
                && t.proof.channel_user_id == receipt.principal && receipts::matches_proof(receipt, &t.proof));
            run(home, &broker.store, rec, plan, &Network::new(home)).await
        }
        Err(reason) => DeliveryResult { first:None, failure:Some(reason) },
    };
    record_outcome(home, rec, Some(&receipt.user_id), result.failure.unwrap_or("delivered")).await;
    result.first.is_some()
}

fn prepare(home: &Path, rec: &ApprovalRecord) -> Result<Plan, &'static str> {
    let proof = super::eligible(home, rec).ok_or("owner_ineligible")?;
    if rec.status != ApprovalStatus::Pending || rec.expires_at().is_none_or(|at| at <= Utc::now()) {
        return Err("request_not_pending");
    }
    if !live_origin(rec) { return Err("origin_unavailable"); }
    let owner = proof.user_id().to_owned();
    let targets = targets(home, rec, &owner)?;
    let projection = super::card::project(home, rec);
    // Only the owner's allowlisted projection crosses the channel boundary.
    // No arbitrary summary, other approval, taint source or raw payload fields.
    let mut lines = vec!["請確認這次操作內容；完整內容也可在網頁查看。".into()];
    if let Some(fields) = projection["display"].as_object() {
        for (key, value) in fields {
            let label = match key.as_str() {
                "account" => "帳號", "from" => "寄件人", "to" => "收件人", "cc" => "副本",
                "bcc" => "密件副本", "subject" => "主旨", "body_preview" | "preview" => "內容預覽",
                "attachments" => "附件", "employee" => "AI 員工", "space" => "空間", "thread" => "討論串",
                "text_display" => "訊息內容", "action" => "操作", "file_name" => "檔案名稱",
                "destination_name" => "目的資料夾", "size" => "大小", "attachment_name" => "附件名稱",
                "rename_before" => "原名稱", "rename_after" => "新名稱", "source_names" => "來源名稱",
                // IDs, raw folder coordinates and unknown future fields remain on the web.
                _ => continue,
            };
            let text = value.as_str().map(str::to_owned).unwrap_or_else(|| value.to_string());
            let clean = duduclaw_security::credential_protection::sanitize_output_text(&text);
            lines.push(format!("{label}：{}",
                crate::markdown_render::untrusted_preview("telegram", &clean, 2000)));
        }
    }
    // Leave room for the complete UUID and fixed scaffold on Telegram. An
    // oversized projection becomes a notice, never a truncated approval body.
    let body = lines.join("\n");
    let body = if body.chars().count() > 3000 {
        "內容較長，請到網頁閱讀完整內容後確認。".to_owned()
    } else { body };
    let valid_until = rec.deadline_rfc3339().ok_or("deadline_unavailable")?;
    let card = card::owner_card(rec.id.as_str(), format!("{body}\n有效期限：{valid_until}\n編號：{}\n請使用本卡按鈕；轉傳的卡片或文字不能決定。", rec.id))
        .ok_or("invalid_request_id")?;
    Ok(Plan { owner, targets, card, digest:crate::approval::decision_digest_at(home, rec), valid_until })
}

fn live_origin(rec: &ApprovalRecord) -> bool {
    let Some(binding) = rec.binding.as_ref() else { return false; };
    if binding.run_origin_kind == "scheduled" { return true; } // eligible rechecks the host source.
    crate::turn_context::decision_context_for(&rec.agent_id, &binding.run_id)
        .is_some_and(|context| context == binding.decision_context)
}

fn same_target(a: &Target, b: &Target) -> bool {
    a.user_id == b.user_id && a.agent == b.agent && a.proof == b.proof
}

/// Re-read the effective record, policy, owner and handshake after async waits.
fn still_authorized(home: &Path, rec: &ApprovalRecord, target: &Target, digest: &str) -> bool {
    let Ok(conn) = crate::review_evidence::audience::readonly_db(&duduclaw_core::private_sqlite::approvals_db_path(&home)) else { return false; };
    let Ok(Some(current)) = crate::approval::store::record_in_connection(&conn, &rec.id) else { return false; };
    if current.status != ApprovalStatus::Pending || current.expires_at().is_none_or(|at| at <= Utc::now())
        || crate::approval::decision_digest_at(home, &current) != digest { return false; }
    let Some(owner) = super::eligible(home, &current) else { return false; };
    live_origin(&current) && owner.user_id() == target.user_id && targets(home, &current, owner.user_id())
        .is_ok_and(|targets| targets.iter().any(|t| same_target(t, target)))
}

/// No payload or cached notify destination can supply the group address.
fn group_origin(home: &Path, rec: &ApprovalRecord) -> Option<TrustedReplyTarget> {
    let binding = rec.binding.as_ref()?;
    if rec.status != ApprovalStatus::Pending || rec.expires_at()? <= Utc::now()
        || binding.run_origin_kind != "ingress" || binding.conversation_audience != ConversationAudience::MultiParty
        || !super::owner_tool_enabled(home, &rec.agent_id, rec.payload["name"].as_str()?) { return None; }
    binding.validate(&rec.payload).ok()?;
    let user = super::requester_user(home, &binding.decision_context, &rec.agent_id)?;
    if rec.on_behalf_of.as_deref() != Some(format!("user:{user}").as_str()) { return None; }
    let target = crate::turn_context::target_for(&rec.agent_id, &binding.run_id)?;
    (target.context == binding.decision_context && target.conversation_audience == ConversationAudience::MultiParty)
        .then_some(target)
}

/// Some owns delivery, including failure: never fall through to a raw card or
/// control-channel fan-out after an owner card was selected.
pub(crate) async fn try_push(home: &Path, rec: &ApprovalRecord) -> Option<DeliveryResult> {
    let lock = crate::approval::decision_service::decision_lock(&format!("owner-delivery:{}", rec.id));
    let _guard = lock.lock().await;
    if let Some(target) = group_origin(home, rec) {
        let sent = crate::notify_push::push_exact_confirmation(&target, GROUP_NOTICE).await.is_some();
        let result = DeliveryResult { first:None, failure:(!sent).then_some("group_notice_failed") };
        record_outcome(home, rec, None, if sent { "group_notice" } else { "group_notice_failed" }).await;
        return Some(result);
    }
    let broker = match ApprovalBroker::open(home) {
        Ok(broker) => broker,
        Err(_) => {
            if rec.binding.is_none() || super::category(home, rec).is_none() { return None; }
            record_outcome(home, rec, None, "approval_store_unavailable").await;
            return Some(DeliveryResult { first:None, failure:Some("approval_store_unavailable") });
        }
    };
    let already = receipts::has_owner_for_approval(&broker.store, &rec.id).await;
    let owner = super::eligible(home, rec);
    if owner.is_none() && matches!(already, Ok(false)) { return None; }
    let result = match already {
        Err(_) => DeliveryResult { first:None, failure:Some("receipt_unavailable") },
        // Do not issue another card on a repeated push, even if retired. Card
        // replacement/synchronization belongs to the receipt-bound handler.
        Ok(true) => return Some(DeliveryResult::default()),
        Ok(false) => match prepare(home, rec) {
            Ok(plan) => run(home, &broker.store, rec, plan, &Network::new(home)).await,
            Err(reason) => DeliveryResult { first:None, failure:Some(reason) },
        },
    };
    record_outcome(home, rec, owner.as_ref().map(|p| p.user_id()), result.failure.unwrap_or("delivered")).await;
    Some(result)
}

#[async_trait::async_trait]
trait OwnerSender: Sync {
    async fn supports_owner(&self, target: &Target) -> bool;
    async fn send_owner(&self, target: &Target, card: &card::ChatCard, rec: &ApprovalRecord,
        check: &(dyn Fn() -> bool + Send + Sync)) -> Result<Option<crate::decision_card::PushedMessage>, ()>;
    async fn replace_owner(&self, target: &Target, message: Option<&crate::decision_card::PushedMessage>) -> bool;
}

#[async_trait::async_trait]
impl OwnerSender for Network<'_> {
    async fn supports_owner(&self, target: &Target) -> bool { self.supports(target).await }
    async fn send_owner(&self, target: &Target, card: &card::ChatCard, rec: &ApprovalRecord,
        check: &(dyn Fn() -> bool + Send + Sync)) -> Result<Option<crate::decision_card::PushedMessage>, ()> {
        self.send_checked(target, card, rec.id.as_str(), check).await
    }
    async fn replace_owner(&self, target: &Target, message: Option<&crate::decision_card::PushedMessage>) -> bool {
        self.replace(target, message).await
    }
}

async fn run(home: &Path, store: &ApprovalStore, rec: &ApprovalRecord, plan: Plan, sender: &impl OwnerSender) -> DeliveryResult {
    let mut reason = "no_proven_dm";
    for target in &plan.targets {
        if !sender.supports_owner(target).await { reason = "channel_unavailable"; continue; }
        let check = || still_authorized(home, rec, target, &plan.digest);
        if !check() { reason = "authority_changed"; continue; }
        let sent = sender.send_owner(target, &plan.card, rec, &check).await;
        let message = match sent {
            Ok(Some(message)) if !message.message_id.is_empty() && message.edit_chat_id == target.proof.proof_dm => message,
            Ok(message) => {
                if !sender.replace_owner(target, message.as_ref()).await { tracing::warn!("owner card replacement failed"); }
                reason = "message_receipt_missing"; continue;
            }
            Err(()) => { reason = "send_failed"; continue; }
        };
        let receipt = receipts::Receipt {
            proof_id: target.proof.proof_id.clone(),
            card_id:uuid::Uuid::new_v4().to_string(), approval_id:rec.id.to_string(), purpose:"rm028".into(),
            user_id:plan.owner.clone(), channel:target.proof.channel.clone(), account:target.proof.proof_account.clone(),
            principal:target.proof.channel_user_id.clone(), dm:target.proof.proof_dm.clone(), message_id:Some(message.message_id.clone()),
            digest:plan.digest.clone(), tier:"owner".into(), valid_until:plan.valid_until.clone(), status:"live".into(), sent_at:Utc::now().to_rfc3339(),
        };
        if receipts::insert(store, &receipt).await.is_err() {
            if !sender.replace_owner(target, Some(&message)).await { tracing::warn!("owner card replacement failed; receipt unavailable"); }
            return DeliveryResult { first:None, failure:Some("receipt_write_failed") };
        }
        if !check() {
            if receipts::retire_owner(store, &receipt.card_id).await.is_err() {
                tracing::warn!("owner receipt retirement failed after authority changed");
            }
            if !sender.replace_owner(target, Some(&message)).await { tracing::warn!("owner card replacement failed"); }
            return DeliveryResult { first:None, failure:Some("authority_changed") };
        }
        return DeliveryResult { first:Some((receipt.channel, receipt.dm)), failure:None };
    }
    DeliveryResult { first:None, failure:Some(reason) }
}

async fn record_outcome(home: &Path, rec: &ApprovalRecord, owner: Option<&str>, outcome: &str) {
    use duduclaw_security::audit::{AuditEvent, Severity};
    let failed = !matches!(outcome, "delivered" | "group_notice");
    if failed { tracing::warn!(approval_id = %rec.id, reason = outcome, "owner card delivery failed; use the dashboard"); }
    let details = json!({"approval_id":rec.id.as_str(), "user_id":owner, "outcome":outcome});
    let event = AuditEvent::new("approval_owner_card_delivery", &rec.agent_id,
        if failed { Severity::Warning } else { Severity::Info }, details.clone());
    let (home, owner) = (home.to_path_buf(), owner.map(str::to_owned));
    let result = tokio::task::spawn_blocking(move || {
        let audit = duduclaw_security::audit::try_append_audit_event(&home, &event);
        let activity = crate::decision_notify::open_user_db(&home).and_then(|db| {
            db.ok_or_else(|| "users database unavailable".to_owned())?.log_action(owner.as_deref(),
                "approval.owner_delivery", owner.as_deref(), Some(&details.to_string()), None)
        });
        audit.and(activity)
    }).await;
    if !matches!(result, Ok(Ok(()))) { tracing::warn!("owner delivery outcome could not be fully recorded"); }
}

#[cfg(test)]
mod tests;
