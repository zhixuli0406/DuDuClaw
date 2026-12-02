//! Owner buttons require an authenticated adapter and the exact RM-028 receipt.
use std::{future::Future, path::{Path, PathBuf}, sync::Arc};
use chrono::Utc;
use crate::approval::{ApprovalBroker, ApprovalId, ApprovalRecord, ApprovalStatus, DecisionContext,
    chat_admin::{press::{PressOrigin, PressOutcome}, receipts},
    decision_service::{self, Decider, DecisionEnv}};
use crate::{channel_reply::ReplyContext, decision_notify::{check_trusted_decision_access, DecisionAccessScope}};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Act { Approve, Edit, Deny }

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Action { pub(crate) act: Act, pub(crate) id: String }

/// Recognize the namespace even when the action is malformed: never downgrade.
pub(crate) fn is_owner(data: &str) -> bool {
    let mut parts = data.split(':');
    matches!((parts.next(), parts.next(), parts.next()),
        (Some("duduclaw"), Some("decide"), Some("own")))
}

pub(crate) fn parse(data: &str) -> Option<Action> {
    let parts: Vec<_> = data.split(':').collect();
    let ["duduclaw", "decide", "own", act, id] = parts.as_slice() else { return None; };
    let act = match *act { "ok" => Act::Approve, "edit" => Act::Edit, "no" => Act::Deny, _ => return None };
    // Canonical full UUID only: no shorthand, whitespace, URN or suffix.
    if uuid::Uuid::parse_str(id).ok()?.to_string() != *id { return None; }
    Some(Action { act, id:(*id).to_owned() })
}

pub(crate) async fn owns(home: &Path, row: &ApprovalRecord) -> bool {
    match ApprovalBroker::open(home) {
        Ok(broker) => receipts::has_owner_for_approval(&broker.store, &row.id).await.unwrap_or(true),
        Err(_) => true,
    }
}

fn refused(reason: &'static str) -> PressOutcome {
    PressOutcome::refused(crate::channel_decision_route::DECISION_REFUSED.into(), reason, false)
}

pub(crate) async fn refusal(home: &Path, context: &DecisionContext, id: Option<&str>,
    reason: &'static str,
) -> PressOutcome {
    super::audit::channel(home, &context.principal_id, &context.channel, id, reason).await;
    refused(reason)
}

pub(crate) async fn handle(ctx: &ReplyContext, context: &DecisionContext, data: &str,
    origin: &PressOrigin, scope: DecisionAccessScope<'_>,
) -> PressOutcome {
    handle_with_resend(ctx, context, data, origin, scope,
        |home, broker, row, receipt| async move { super::deliver::resend(&home, &broker, &row, &receipt).await }).await
}

async fn handle_with_resend<F, Fut>(ctx: &ReplyContext, context: &DecisionContext, data: &str,
    origin: &PressOrigin, scope: DecisionAccessScope<'_>, resend: F,
) -> PressOutcome
where F: FnOnce(PathBuf, ApprovalBroker, ApprovalRecord, receipts::Receipt) -> Fut,
      Fut: Future<Output = bool>,
{
    let action = parse(data);
    let outcome = match action.as_ref() {
        Some(action) => handle_action(ctx, context, action, origin, scope, resend).await,
        None => refused("invalid_action"),
    };
    let reason = outcome.refused_reason.unwrap_or(if action.as_ref().is_some_and(|a| a.act == Act::Edit) {
        "edit_prompt"
    } else { "decided" });
    super::audit::channel(&ctx.home_dir, &context.principal_id, &context.channel,
        action.as_ref().map(|a| a.id.as_str()), reason).await;
    outcome
}

async fn handle_action<F, Fut>(ctx: &ReplyContext, context: &DecisionContext, action: &Action,
    origin: &PressOrigin, scope: DecisionAccessScope<'_>, resend: F,
) -> PressOutcome
where F: FnOnce(PathBuf, ApprovalBroker, ApprovalRecord, receipts::Receipt) -> Fut,
      Fut: Future<Output = bool>,
{
    let home = &ctx.home_dir;
    if context.validate().is_err() || !matches!(context.channel.as_str(), "telegram" | "googlechat")
        || check_trusted_decision_access(ctx, context, scope, "").await.is_err() {
        return refused("channel_access");
    }
    if !origin.private || origin.dm != context.conversation_id { return refused("not_private"); }
    let Some(message) = origin.message_id.as_deref().filter(|s| !s.is_empty()) else { return refused("message_id_missing"); };
    let owned_home = home.clone();
    let opened = tokio::task::spawn_blocking(move || {
        let broker = ApprovalBroker::open(&owned_home)?;
        let users = crate::decision_notify::open_user_db(&owned_home)?.map(Arc::new);
        Ok::<_, String>((broker, users))
    }).await;
    let Ok(Ok((broker, users))) = opened else { return refused("store_unavailable"); };
    let lock = decision_service::decision_lock(&format!("owner-press:{}", action.id));
    let _guard = lock.lock().await;
    let receipt = match receipts::lookup_owner_message(&broker.store, &context.channel, &origin.account, &origin.dm, message).await {
        Ok(Some(receipt)) => receipt,
        _ => return refused("receipt_missing"),
    };
    if receipt.approval_id != action.id || receipt.principal != context.principal_id
        || receipt.purpose != "rm028" || receipt.tier != "owner" {
        return refused("receipt_mismatch");
    }
    if receipt.status != "live" || !chrono::DateTime::parse_from_rfc3339(&receipt.valid_until).is_ok_and(|at| at > Utc::now()) {
        return refused("receipt_not_live");
    }
    let id = ApprovalId::from(action.id.clone());
    let current = match broker.get(&id).await {
        Ok(Some(row)) => row,
        _ => return refused("row_unavailable"),
    };
    if current.status != ApprovalStatus::Pending || current.expires_at().is_none_or(|at| at <= Utc::now()) {
        return refused("request_not_pending");
    }
    let (check_home, check_row, check_receipt) = (home.clone(), current.clone(), receipt.clone());
    let checked = tokio::task::spawn_blocking(move || {
        let proof = super::eligible(&check_home, &check_row)?;
        if proof.user_id() != check_receipt.user_id
            || !super::deliver::receipt_identity(&check_home, &check_row, &check_receipt) { return None; }
        Some((proof, crate::approval::decision_digest_at(&check_home, &check_row)))
    }).await;
    let Ok(Some((proof, digest))) = checked else { return refused("owner_ineligible"); };
    if digest != receipt.digest {
        if !matches!(receipts::retire_owner(&broker.store, &receipt.card_id).await, Ok(true)) {
            return refused("receipt_mark_failed");
        }
        let sent = resend(home.clone(), broker, current, receipt).await;
        return PressOutcome::refused(if sent { "內容已更新，已送出新卡。請閱讀新卡後再決定。" }
            else { "內容已更新，這張卡已失效。請到網頁重新確認。" }.into(), "digest_mismatch", true);
    }
    if action.act == Act::Edit {
        // Retire the button receipt and arm a single reply atomically. A repeat
        // press cannot extend the deadline or revive the original card.
        if super::edit_reply::begin(&broker.store, &receipt, context).await.is_err() {
            return refused("edit_start_failed");
        }
        let reply = "請直接回覆這則訊息說明要怎麼改（10 分鐘內，且原確認期限仍有效）。回覆「取消」可取消這次操作。".to_owned();
        return PressOutcome { reply:reply.clone(), card_text:Some(reply), card_link:None, refused_reason:None };
    }
    let approve = action.act == Act::Approve;
    let proof = match proof.for_channel_decision(&current, &receipt, approve) {
        Ok(proof) => proof, Err(_) => return refused("owner_ineligible"),
    };
    let env = DecisionEnv { home:home.clone(), registry:Some(ctx.registry.clone()), broker, users };
    match decision_service::decide(&env, &id, approve, "", &Decider::Owner(proof)).await {
        Ok(_) => {
            let reply = if approve { "已確認送出；執行結果會另行通知。" } else { "已取消，這次操作不會執行。" }.to_owned();
            PressOutcome { reply:reply.clone(), card_text:Some(reply), card_link:None, refused_reason:None }
        }
        Err(_) => refused("decision_refused"),
    }
}

#[cfg(test)]
pub(crate) mod tests;
