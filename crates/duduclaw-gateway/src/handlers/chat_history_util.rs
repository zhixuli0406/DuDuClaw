//! Split out of the pre-split `handlers.rs` (P12b). Pure movement.

#[allow(unused_imports)]
use super::*;

// ── Run inspector helpers (G12) ────────────────────────────────────────────
//
// Pure functions (no I/O beyond the jsonl loader) so the run derivation is
// unit-testable. A run = one `user` turn → the next `assistant` turn of the
// same session; tool receipts are matched by agent + time window from the MCP
// audit trail. No new store is invented — everything derives from what the
// gateway already persists.

/// Default / max page size for `runs.list`.
pub(crate) const RUNS_LIST_DEFAULT_LIMIT: usize = 50;
pub(crate) const RUNS_LIST_MAX_LIMIT: usize = 200;

/// WP3 — `chat.sessions.list` page size (default / hard cap).
pub(crate) const CHAT_SESSIONS_LIST_DEFAULT_LIMIT: usize = 50;
pub(crate) const CHAT_SESSIONS_LIST_MAX_LIMIT: usize = 200;
/// WP3 — `chat.sessions.history` turn count (default / hard cap). Sessions
/// auto-compress at 50k tokens, so live turn counts stay bounded well below
/// this; the cap only guards against a pathological pre-compression backlog.
pub(crate) const CHAT_HISTORY_DEFAULT_LIMIT: usize = 500;
pub(crate) const CHAT_HISTORY_MAX_LIMIT: usize = 2000;
/// WP3 — per-message character cap for history payloads (CJK-safe; normal
/// turns pass through whole, only pathological single messages are bounded).
pub(crate) const CHAT_HISTORY_MSG_MAX_CHARS: usize = 20_000;

/// O-4→O-3 resume wiring: reconstruct a `chat.sessions.history` row's display
/// text and (for assistant turns) inline artifact from the raw session-store
/// content.
///
/// `SessionManager::append_message("assistant", …)` is called from inside
/// `channel_reply::build_reply_with_session_inner`, which runs BEFORE the
/// live-path `strip_operator_pending_marker` call in its two guarded
/// wrappers (`build_guarded_reply_for_agent` /
/// `build_guarded_reply_with_session` — see
/// `channel_reply::strip_operator_pending_marker`'s doc comment; these
/// replaced the former `*_with_artifact` spellings). So the session store
/// holds the RAW text, marker and all; only
/// the live socket frame ever saw the stripped half. Replaying the same
/// strip+map here on read is what makes a resumed conversation reconstruct
/// the same confirm-action card the live frame carried, instead of leaking
/// the bare `<system_operator_pending>…</system_operator_pending>` tag into
/// the transcript.
///
/// Order matters: strip the sender-prefix and operator-pending tag BEFORE
/// truncating. Truncating first could cut a marker in half, and
/// `strip_system_operator_pending_tag` fails open (returns the input
/// unchanged) when it can't find a matching close tag — that would leave a
/// truncated, still-visible marker fragment in the displayed text. Stripping
/// first guarantees the truncation only ever sees ordinary human text.
///
/// `os_operator::strip_system_operator_pending_tag` is a fail-open no-op on
/// ordinary text (the overwhelming majority of rows never went through O-4),
/// and `os_operator::marker_to_artifact` fails closed to `None` on anything
/// it can't map — a malformed or unmappable marker degrades to plain text,
/// never a broken card. Only assistant turns are ever eligible: the marker is
/// only ever produced in assistant output, so user/system rows pass through
/// with no artifact. Pure — exported for tests.
pub(crate) fn chat_history_row_content_and_artifact(role: &str, raw_content: &str) -> (String, Option<Value>) {
    let prefix_stripped = crate::channel_reply::strip_sender_prefix(raw_content);
    let (body, artifact) = if role == "assistant" {
        let (stripped, marker) =
            crate::os_operator::strip_system_operator_pending_tag(prefix_stripped);
        let artifact = marker
            .as_ref()
            .and_then(crate::os_operator::marker_to_artifact);
        (stripped, artifact)
    } else {
        (prefix_stripped.to_string(), None)
    };
    // CJK-safe cap — long single turns are bounded so the payload stays sane;
    // normal messages pass through whole.
    let content = duduclaw_core::truncate_chars(&body, CHAT_HISTORY_MSG_MAX_CHARS);
    (content, artifact)
}

/// Host-owned correlations only. This function never examines message text.
pub(crate) fn chat_history_card_candidates(
    entry: &crate::session::WebChatHistoryMessage,
    turns: &std::collections::BTreeMap<String, Vec<crate::session::StoredCardRef>>,
) -> Vec<crate::session::StoredCardRef> {
    if entry.message.role != "assistant" || entry.notice_kind.as_deref() == Some("turn_failure") {
        return Vec::new();
    }
    let mut cards = entry.turn_id.as_ref().and_then(|turn| turns.get(turn)).cloned().unwrap_or_default();
    if let Some(card) = &entry.card_ref { cards.push(card.clone()); }
    cards.retain(crate::session::StoredCardRef::valid);
    let mut seen = std::collections::BTreeSet::new();
    cards.retain(|card| seen.insert((match card.kind {
        crate::webchat::CardKind::Approval => 0,
        crate::webchat::CardKind::Task => 1,
        crate::webchat::CardKind::OwnerAsk => 2,
    }, card.id.clone())));
    cards
}

impl MethodHandler {
    /// A task notice stores content (including questions), not just a card ref.
    /// Recheck its task before replaying the body after an audience change.
    pub(crate) async fn chat_history_task_notice_visible(
        &self, ctx: &UserContext, session: &str, entry: &crate::session::WebChatHistoryMessage,
    ) -> bool {
        let Some(card) = entry.card_ref.as_ref()
            .filter(|card| matches!(card.kind, crate::webchat::CardKind::Task))
        else { return true; };
        if !card.valid() { return false; }
        let Ok(store) = self.task_store().await else { return false; };
        let Ok((task, _)) = self.authorize_private_task_read(&store, ctx, &card.id, AccessLevel::Viewer).await
        else { return false; };
        task.source_channel.as_deref() == Some("webchat")
            && task.source_chat_id.as_deref() == Some(session)
    }

    /// Loading a conversation is not authority to read its referenced cards.
    /// Missing identity, origin, record or ACL always omits the reference.
    pub(crate) async fn chat_history_cards(
        &self, ctx: &UserContext, session: &str,
        entries: &[&crate::session::WebChatHistoryMessage],
    ) -> std::collections::BTreeMap<i64, Vec<crate::webchat::CardRef>> {
        use crate::session::StoredCardRef;
        use crate::webchat::{CardKind, CardRef};
        let mut result = std::collections::BTreeMap::new();
        let mut turns: std::collections::BTreeMap<String, Vec<StoredCardRef>> = Default::default();
        let broker = crate::approval::ApprovalBroker::open(&self.home_dir).ok();
        let origins = match &broker {
            Some(broker) => broker.records_for_session(session).await.unwrap_or_default(),
            None => Vec::new(),
        };
        for (turn, id) in &origins {
            turns.entry(turn.clone()).or_default().push(StoredCardRef { kind: CardKind::Approval, id: id.to_string() });
        }
        let task_store = self.task_store().await.ok();
        let tasks = match &task_store {
            Some(store) => store.cards_for_session(session).await.unwrap_or_default(),
            None => Vec::new(),
        };
        for (turn, task) in &tasks {
            if let Some(turn) = turn {
                turns.entry(turn.clone()).or_default().push(StoredCardRef { kind: CardKind::Task, id: task.id.clone() });
            }
        }
        for entry in entries {
            for card in chat_history_card_candidates(entry, &turns) {
                let Some((fresh, department)) = super::approval_visibility::fresh_reader(&self.home_dir, ctx) else { continue; };
                let at = match card.kind {
                    CardKind::OwnerAsk => {
                        if fresh.origin != duduclaw_auth::acl::ContextOrigin::DashboardSession { continue; }
                        let Some(rc) = self.reply_ctx.read().await.clone() else { continue; };
                        let Ok(store) = crate::owner_ask::store::Store::existing(&self.home_dir) else { continue; };
                        let Ok(Some(ask)) = store.get(&card.id) else { continue; };
                        if ask.kind == "chat" {
                            if crate::owner_ask::chat::webchat_question(&self.home_dir,
                                &rc.session_manager, &card.id, &fresh.user_id).await.is_err()
                                || ask.session_id.as_deref() != Some(session) { continue; }
                        } else if crate::owner_ask::background::question_in_session(&self.home_dir,
                            &ask, session, &fresh.user_id).is_err() { continue; }
                        let Some(at) = chrono::DateTime::from_timestamp_millis(ask.asked_at) else { continue; };
                        at.to_rfc3339()
                    }
                    CardKind::Approval => {
                        let Some(broker) = &broker else { continue; };
                        if !origins.iter().any(|(_, id)| id.to_string() == card.id) { continue; }
                        let Ok(Some(record)) = broker.get(&crate::approval::ApprovalId::from(card.id.clone())).await else { continue; };
                        let home = self.home_dir.clone();
                        let reader = fresh.clone();
                        let check_record = record.clone();
                        let visible = tokio::task::spawn_blocking(move || {
                            super::approval_visibility::ApprovalVisibility::load(&home, &check_record, &reader)
                                .may_read(&check_record, &reader, department.as_deref())
                        }).await.unwrap_or(false);
                        if !visible { continue; }
                        record.created_at
                    }
                    CardKind::Task => {
                        if !tasks.iter().any(|(_, task)| task.id == card.id) { continue; }
                        let Some(store) = &task_store else { continue; };
                        let Ok(Some(task)) = store.get_task(&card.id).await else { continue; };
                        let Ok(reader) = super::task_privacy::TaskReader::new(&self.home_dir, &fresh) else { continue; };
                        if reader.hides(&task.assigned_to) { continue; }
                        if task.source_channel.as_deref() != Some("webchat") || task.source_chat_id.as_deref() != Some(session)
                            || !super::task_privacy::task_content_visible(&self.home_dir, &fresh, &task.id, &task.assigned_to)
                        { continue; }
                        task.created_at
                    }
                };
                let Ok(at) = chrono::DateTime::parse_from_rfc3339(&at) else { continue; };
                result.entry(entry.id).or_insert_with(Vec::new).push(CardRef { kind: card.kind, id: card.id, at: at.with_timezone(&chrono::Utc) });
            }
        }
        result
    }
}
