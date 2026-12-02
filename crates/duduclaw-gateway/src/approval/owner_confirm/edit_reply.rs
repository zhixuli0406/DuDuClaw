//! One receipt-bound, authenticated reply. Never send raw comments to chat routing.
use std::sync::Arc;
use chrono::Utc;
use rusqlite::{OptionalExtension, params};
use crate::approval::{ApprovalId, ApprovalBroker, ApprovalStore, ApprovalStatus, DecisionContext,
    begin_live_write, commit_live_write, verify_live_io,
    chat_admin::{receipts::{self, Receipt}, press::{PressOrigin, PressOutcome}},
    decision_service::{self, Decider, DecisionEnv}};
use crate::{channel_reply::ReplyContext, decision_notify::{check_trusted_decision_access, DecisionAccessScope}};

/// Persist bare encoded data; the feedback consumer supplies the single frame.
/// The bound payload is never updated by this path.
pub(super) fn comment_answer(raw: &str) -> Result<String, String> {
    if raw.trim().is_empty() || raw.chars().count() > 500 {
        return Err("edit_note requires 1–500 characters".into());
    }
    Ok(duduclaw_core::prepared_prompt::PreparedPrompt::data(raw).to_string())
}

pub(super) async fn begin(store: &ApprovalStore, receipt: &Receipt, context: &DecisionContext) -> Result<(), String> {
    context.validate()?;
    let now = Utc::now().timestamp_millis();
    let deadline = chrono::DateTime::parse_from_rfc3339(&receipt.valid_until)
        .map_err(|e| e.to_string())?.timestamp_millis().min(now + 600_000);
    if deadline <= now { return Err("edit expired".into()); }
    let mut conn = store.conn.lock().await;
    let tx = begin_live_write(&mut conn)?;
    let pending = tx.query_row("SELECT status FROM approvals WHERE id=?1", [&receipt.approval_id],
        |r| r.get::<_, String>(0)).map_err(|e| e.to_string())?;
    if pending != "pending" || !receipts::owner_matches(&tx, receipt) || receipt.status != "live" {
        return Err("receipt changed".into());
    }
    tx.execute("INSERT INTO owner_edit_replies (card_id,account_id,started_at,deadline,status)
        VALUES (?1,?2,?3,?4,'awaiting')", params![receipt.card_id,context.account_id,now,deadline])
        .map_err(|e| e.to_string())?;
    let n = tx.execute("UPDATE chat_admin_cards SET status='retired'
        WHERE card_id=?1 AND purpose='rm028' AND status='live'", [&receipt.card_id]).map_err(|e| e.to_string())?;
    if n != 1 { return Err("receipt changed".into()); }
    commit_live_write(tx)
}

pub(super) fn claimed_in_connection(conn: &rusqlite::Connection, card: &str) -> bool {
    conn.query_row("SELECT status,deadline FROM owner_edit_replies WHERE card_id=?1", [card], |r|
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
        .is_ok_and(|(status, deadline)| status == "claimed" && Utc::now().timestamp_millis() < deadline)
}

/// Verified ingress supplies private=true; unverified transports may only
/// suppress an owner reply with private=false. IDs and Unix-millisecond times
/// are transport metadata, never text or an embedded quoted body. Coarse
/// Telegram timestamps are compared at their native second precision.
pub(crate) async fn intercept(ctx: &ReplyContext, context: &DecisionContext, origin: &PressOrigin,
    reply_id: &str, sent_at: Option<i64>, raw: &str,
) -> Option<PressOutcome> {
    let message = origin.message_id.as_deref()?;
    let broker = match ApprovalBroker::open(&ctx.home_dir) {
        Ok(broker) => broker,
        Err(_) => return Some(refuse(ctx, context, None, "edit_store_unavailable").await),
    };
    let receipt = match receipts::lookup_owner_message(&broker.store, &context.channel, &origin.account, &origin.dm, message).await {
        Ok(Some(receipt)) => receipt,
        Ok(None) => return None,
        Err(_) => return Some(refuse(ctx, context, None, "edit_receipt_unavailable").await),
    };
    // Ordinary quotes of live/consumed cards are conversation, not edit replies.
    if matches!(receipt.status.as_str(), "live" | "consumed") { return None; }
    let armed = {
        let conn = broker.store.conn.lock().await;
        conn.query_row("SELECT EXISTS(SELECT 1 FROM owner_edit_replies WHERE card_id=?1)",
            [&receipt.card_id], |r| r.get::<_, bool>(0))
    };
    match armed {
        Ok(false) => return None,
        Ok(true) => (),
        Err(_) => return Some(refuse(ctx, context, None, "edit_store_unavailable").await),
    }
    let result = submit(ctx, context, origin, reply_id, sent_at, raw, broker, &receipt).await;
    let (text, reason) = match result {
        Ok(cancelled) => (if cancelled { "已取消，這次操作不會執行。" } else {
            "修改意見已記錄，原操作已拒絕；重新擬定後需要再次確認。"
        }.to_owned(), if cancelled { "edit_cancelled" } else { "edit_submitted" }),
        Err(reason) => (format!("{} 請到網頁查看卡片並處理。", crate::channel_decision_route::DECISION_REFUSED), reason),
    };
    super::audit::channel(&ctx.home_dir, &context.principal_id, &context.channel,
        Some(&receipt.approval_id), reason).await;
    Some(PressOutcome { card_text:matches!(reason, "edit_cancelled" | "edit_submitted").then(|| text.clone()),
        reply:text, card_link:None, refused_reason:(!matches!(reason, "edit_cancelled" | "edit_submitted")).then_some(reason) })
}

async fn refuse(ctx: &ReplyContext, context: &DecisionContext, id: Option<&str>, reason: &'static str) -> PressOutcome {
    super::audit::channel(&ctx.home_dir, &context.principal_id, &context.channel, id, reason).await;
    PressOutcome::refused(crate::channel_decision_route::DECISION_REFUSED.to_owned(), reason, false)
}

async fn submit(ctx: &ReplyContext, context: &DecisionContext, origin: &PressOrigin,
    reply_id: &str, sent_at: Option<i64>, raw: &str, broker: ApprovalBroker, receipt: &Receipt,
) -> Result<bool, &'static str> {
    if context.validate().is_err() || !matches!(context.channel.as_str(), "telegram" | "googlechat")
        || !origin.private || origin.dm != context.conversation_id
        || receipt.principal != context.principal_id || receipt.purpose != "rm028" || receipt.tier != "owner"
        || reply_id.is_empty() || Some(reply_id) == origin.message_id.as_deref()
        || check_trusted_decision_access(ctx, context, DecisionAccessScope {
            channel_id:None, guild_id:None, session_id:None,
        }, "").await.is_err() {
        return Err("edit_identity_refused");
    }
    let lock = decision_service::decision_lock(&format!("owner-press:{}", receipt.approval_id));
    let _guard = lock.lock().await;
    // Only an exact cancel token has control meaning; everything else is data.
    let cancelled = matches!(raw.trim(), "取消" | "/cancel");
    let id = ApprovalId::from(receipt.approval_id.clone());
    let row = broker.get(&id).await.map_err(|_| "edit_store_unavailable")?.ok_or("edit_row_missing")?;
    if row.status != ApprovalStatus::Pending || row.expires_at().is_none_or(|at| at <= Utc::now()) {
        return Err("edit_request_not_pending");
    }
    let proof = super::eligible(&ctx.home_dir, &row).ok_or("edit_owner_ineligible")?;
    if proof.user_id() != receipt.user_id || !super::deliver::receipt_identity(&ctx.home_dir, &row, receipt)
        || crate::approval::decision_digest_at(&ctx.home_dir, &row) != receipt.digest {
        return Err("edit_binding_changed");
    }
    {
        let mut conn = broker.store.conn.lock().await;
        verify_live_io().map_err(|_| "edit_store_unavailable")?;
        let tx = begin_live_write(&mut conn).map_err(|_| "edit_store_unavailable")?;
        let state = tx.query_row("SELECT account_id,started_at,deadline,status FROM owner_edit_replies WHERE card_id=?1",
            [&receipt.card_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?)))
            .optional().map_err(|_| "edit_store_unavailable")?.ok_or("edit_not_armed")?;
        if state.0 != context.account_id || state.3 != "awaiting" || receipt.status != "retired"
            || !receipts::owner_matches(&tx, receipt) { return Err("edit_not_armed"); }
        let now = Utc::now().timestamp_millis();
        if now >= state.2 {
            tx.execute("UPDATE owner_edit_replies SET status='expired' WHERE card_id=?1 AND status='awaiting'",
                [&receipt.card_id]).map_err(|_| "edit_store_unavailable")?;
            commit_live_write(tx).map_err(|_| "edit_store_unavailable")?;
            return Err("edit_expired");
        }
        if sent_at.is_none_or(|at| {
            let before_start = if context.channel == "telegram" {
                at.div_euclid(1000) < state.1.div_euclid(1000)
            } else { at < state.1 };
            before_start || at > now || at >= state.2
        }) {
            return Err("edit_message_time");
        }
        let n = tx.execute("UPDATE owner_edit_replies SET status='claimed',reply_id=?2
            WHERE card_id=?1 AND status='awaiting'", params![receipt.card_id,reply_id]).map_err(|_| "edit_store_unavailable")?;
        if n != 1 { return Err("edit_already_claimed"); }
        commit_live_write(tx).map_err(|_| "edit_store_unavailable")?;
    }
    // A failed one-shot claim is never retried through chat. Log the failure
    // and leave recovery to a fresh digest-bound web decision.
    let result = async {
        let proof = proof.for_channel_edit(&row, receipt, (!cancelled).then_some(raw))
            .map_err(|_| "edit_note_invalid")?;
        let users = crate::decision_notify::open_user_db(&ctx.home_dir)
            .map_err(|_| "edit_users_unavailable")?.map(Arc::new);
        let env = DecisionEnv { home:ctx.home_dir.clone(), registry:Some(ctx.registry.clone()), broker, users };
        decision_service::decide(&env, &id, false, "", &Decider::Owner(proof)).await
            .map_err(|_| "edit_decision_refused")?;
        Ok::<(), &'static str>(())
    }.await;
    if let Err(reason) = result {
        tracing::warn!(reason, "owner edit claim did not finish; owner can decide on the web");
        return Err(reason);
    }
    Ok(cancelled)
}

#[cfg(test)]
#[path = "edit_reply_tests.rs"]
pub(crate) mod tests;
