//! Transactional notice append. Delivery remains the caller's responsibility.

use std::path::Path;
use crate::redaction_sources::RedactionState;
use rusqlite::{Connection, params};
use super::{Landing, OutboundSkip};
use crate::session_notice::NoticeKind;

/// Only the successfully sent text, never an attempted or unsent remainder.
#[derive(Clone)]
pub(crate) struct OutboundNotice {
    pub kind: NoticeKind,
    pub source: String,
    pub name: String,
    pub text: String,
    pub sent_at: String,
    pub platform_ids: Vec<String>,
}

/// Call once after successful delivery. Errors are history-only diagnostics:
/// never retry a delivery or change its outcome because recording failed.
pub(crate) async fn record_outbound(
    home: &Path, landing: &Landing, notice: &OutboundNotice,
) -> Result<Option<i64>, OutboundSkip> {
    record_with(home, landing, notice, crate::redaction_sources::current(home)).await
}

pub(super) async fn record_with(
    home: &Path, landing: &Landing, notice: &OutboundNotice,
    redaction: RedactionState,
) -> Result<Option<i64>, OutboundSkip> {
    let home = home.to_owned();
    let landing = landing.clone();
    let notice = notice.clone();
    let result = tokio::task::spawn_blocking(move || append(&home, &landing, &notice, &redaction))
        .await.unwrap_or(Err(OutboundSkip::Db));
    match result {
        Ok((id, redaction_failed)) => {
            if redaction_failed {
                // A committed placeholder counts only as redaction_failed.
                OutboundSkip::RedactionFailed.observed();
            } else {
                super::RECORDED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                tracing::info!("Outbound notice recorded");
            }
            Ok(Some(id))
        }
        Err(reason) => Err(reason.observed()),
    }
}

fn append(
    home: &Path, landing: &Landing, notice: &OutboundNotice,
    redaction: &RedactionState,
) -> Result<(i64, bool), OutboundSkip> {
    append_inner(home, landing, notice, redaction,
        #[cfg(test)] || {},
        #[cfg(test)] || {},
    )
}

pub(super) fn append_inner(
    home: &Path, landing: &Landing, notice: &OutboundNotice,
    redaction: &RedactionState,
    #[cfg(test)] after_revalidation: impl FnOnce(),
    #[cfg(test)] before_commit: impl FnOnce(),
) -> Result<(i64, bool), OutboundSkip> {
    if !super::config::record_outbound_notices(home) { return Err(OutboundSkip::Disabled); }
    if landing.channel == "telegram"
        || home.canonicalize().map_err(|_| OutboundSkip::Db)? != landing.home
        || crate::takeover::is_target_paused(home, &landing.channel, &landing.chat_id)
        || matches!(notice.kind, NoticeKind::ContinuedFrom)
    { return Err(OutboundSkip::NoLanding); }
    let redact = |text: &str| crate::redaction_sources::redact_outbound_notice(
        redaction, &landing.owner, &landing.session, &landing.sending_agent, text);
    let mut body = redact(&notice.text);
    let mut name = redact(&notice.name);
    let withheld = crate::redaction_sources::OUTBOUND_NOTICE_WITHHELD;
    let redaction_failed = body == withheld || name == withheld;
    if redaction_failed {
        body = withheld.to_owned();
        name.clear();
    } else if landing.owner != landing.sending_agent {
        // Readers strip the envelope, so preserve sender attribution in the
        // visible payload as well as the trusted `from` attribute.
        body = format!("〔由 {} 送出〕\n{body}", landing.sending_agent);
    }
    let sent_at = chrono::DateTime::parse_from_rfc3339(&notice.sent_at)
        .map_err(|_| OutboundSkip::NoLanding)?.to_rfc3339();
    let content = crate::session_notice::format_notice(notice.kind, &notice.source, &name,
        &landing.sending_agent, &sent_at, &body);
    // Lock order matches auth: users.db reservation (or its creation lock)
    // BEFORE sessions.db. Keep the guard alive through tx.commit(), including
    // when resolve observed no users.db. Vault I/O finishes before either lock.
    let _binding_guard = super::landing::revalidate_member_route(landing)?;
    #[cfg(test)]
    after_revalidation();
    // No sessions.db CREATE: deleted databases must never be revived by a late send.
    // Session creation below requires an absent pre-send snapshot and absent row.
    let mut conn = Connection::open_with_flags(home.join("sessions.db"), rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|_| OutboundSkip::Db)?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|_| OutboundSkip::Db)?;
    for alternative in &landing.alternatives {
        if super::landing::state(&tx, alternative)?.is_some() { return Err(OutboundSkip::NoLanding); }
    }
    let current = super::landing::state(&tx, &landing.session)?;
    match (&landing.generation, current) {
        (Some(expected), Some(current)) if !current.cleared
            && current.owner == landing.owner && current.generation == *expected => {},
        (None, None) => {},
        _ => return Err(OutboundSkip::Cleared),
    }
    crate::isolation_label_stores::check_label_writable_at(&tx, &landing.owner).map_err(|_| OutboundSkip::NoLanding)?;
    if !super::config::record_outbound_notices(home) { return Err(OutboundSkip::Disabled); }
    if crate::takeover::is_target_paused(home, &landing.channel, &landing.chat_id) {
        return Err(OutboundSkip::NoLanding);
    }
    let now = chrono::Utc::now().to_rfc3339();
    crate::session_origin::store::insert_or_stamp(&tx, &landing.session, &landing.owner,
        &crate::session_origin::SessionOrigin::of_kind(crate::session_origin::OriginKind::Channel), true, &now)
        .map_err(|_| OutboundSkip::Db)?;
    let id = append_notice(&tx, &landing.session, &content, notice.kind, None, &now)
        .map_err(|_| OutboundSkip::Db)?;
    for platform_id in &notice.platform_ids {
        // No replacement: a collision cannot redirect another conversation's
        // receipt. Roll back the entire append instead.
        tx.execute("INSERT INTO message_session_map
            (channel, message_id, session_id, created_at, session_message_id, direction, conversation)
            VALUES (?1, ?2, ?3, ?4, ?5, 'out', ?6)",
            params![landing.channel, platform_id, landing.session, now, id, landing.conversation])
            .map_err(|_| OutboundSkip::Db)?;
    }
    #[cfg(test)]
    before_commit();
    tx.commit().map_err(|_| OutboundSkip::Db)?;
    Ok((id, redaction_failed))
}

/// Shared RM-165 persistence boundary for host-authored data notices. Callers
/// hold the transaction and their destination-specific authorization leases.
fn append_notice(
    tx: &rusqlite::Transaction<'_>, session: &str, content: &str,
    kind: NoticeKind, card_ref: Option<&str>, now: &str,
) -> rusqlite::Result<i64> {
    let tokens = (content.chars().count() as i64 / 3).max(1);
    tx.execute("INSERT INTO session_messages
        (session_id, role, content, tokens, timestamp, hidden, notice_kind, card_ref)
        VALUES (?1, 'assistant', ?2, ?3, ?4, 0, ?5, ?6)",
        params![session, content, tokens, now, kind.as_str(), card_ref])?;
    let id = tx.last_insert_rowid();
    tx.execute(&format!("UPDATE sessions SET total_tokens=total_tokens+?1, last_active=?2, {} WHERE id=?3",
        crate::session::UNARCHIVE_ON_ACTIVITY), params![tokens, now, session])?;
    Ok(id)
}

pub(crate) fn migrate_goal_receipts(conn: &Connection) -> rusqlite::Result<()> {
    // Deliberately survive message deletion: a retry must not resurrect a
    // cleared notice. Insertion and its receipt always commit together.
    conn.execute_batch("CREATE TABLE IF NOT EXISTS goal_webchat_receipts (
        task_id TEXT NOT NULL, event TEXT NOT NULL, revision TEXT NOT NULL,
        session_id TEXT NOT NULL, session_message_id INTEGER NOT NULL,
        PRIMARY KEY(task_id, event, revision)
    )")
}

/// Exact WebChat landing only; scheduled_webchat holds the owner/generation,
/// ACL and edition fences. Redact and encode raw result text exactly once.
/// Returns false for an already committed logical event.
pub(crate) fn append_webchat_goal(
    tx: &rusqlite::Transaction<'_>, home: &Path, session: &str,
    task: &crate::task_store::TaskRow, event: &str, text: &str, now: &str,
) -> Result<bool, String> {
    use rusqlite::OptionalExtension;
    if !matches!(event, "completed" | "needs_human" | "observer" | "goal.question") {
        return Err("unknown_goal_notice_event".into());
    }
    // Bookkeeping timestamps do not identify an event. The durable authority
    // epoch changes on a new attempt/transition; questions also have an ask id.
    let revision = if event == "completed" {
        task.completed_at.as_deref().filter(|at| !at.trim().is_empty()).map(str::to_owned)
            .unwrap_or_else(|| format!("completion:{}:{}:{}", task.id, task.status, task.authority_revision))
    } else {
        let question = task.pending_question_json.as_deref()
            .and_then(|raw| serde_json::from_str::<crate::task_store::PendingQuestion>(raw).ok())
            .map(|question| question.asked_at.to_rfc3339());
        serde_json::json!(["transition", task.id, task.status, task.authority_revision, question]).to_string()
    };
    let existing: Option<String> = tx.query_row(
        "SELECT session_id FROM goal_webchat_receipts WHERE task_id=?1 AND event=?2 AND revision=?3",
        params![task.id, event, revision], |r| r.get(0)).optional()
        .map_err(|_| "goal_receipt_unreadable")?;
    if let Some(existing) = existing {
        return if existing == session { Ok(false) } else { Err("goal_receipt_target_mismatch".into()) };
    }
    let redaction = crate::redaction_sources::current(home);
    let text = crate::redaction_sources::redact_outbound_notice(
        &redaction, &task.assigned_to, session, &task.assigned_to, text);
    let content = crate::session_notice::format_notice(NoticeKind::EmployeeNotice,
        "goal", "", &task.assigned_to, now, &crate::scheduled_webchat::bound(&text));
    let card = crate::session::StoredCardRef {
        kind: crate::webchat::CardKind::Task, id: task.id.clone(),
    };
    if !card.valid() { return Err("invalid chat card reference".into()); }
    let card = serde_json::to_string(&card).map_err(|_| "task_card_unserializable")?;
    let id = append_notice(tx, session, &content, NoticeKind::EmployeeNotice, Some(&card), now)
        .map_err(|_| "goal_notice_write_failed")?;
    tx.execute("INSERT INTO goal_webchat_receipts
        (task_id,event,revision,session_id,session_message_id) VALUES (?1,?2,?3,?4,?5)",
        params![task.id, event, revision, session, id]).map_err(|_| "goal_receipt_write_failed")?;
    Ok(true)
}
