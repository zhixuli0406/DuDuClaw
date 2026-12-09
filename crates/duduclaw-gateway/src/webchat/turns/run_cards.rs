//! Host-correlated card references only; model output is never an input.
use super::*;
use crate::handlers::approval_visibility::{ApprovalVisibility, fresh_reader};
use crate::session::StoredCardRef;
use crate::webchat::{CardKind, CardRef};

pub(super) struct TurnCards {
    reader: Option<duduclaw_auth::UserContext>,
    sent: std::collections::BTreeSet<String>,
}

impl TurnCards {
    pub(super) fn new(user: &str, credential: Option<&crate::webchat::ChatCredential>) -> Self {
        let reader = match credential {
            Some(crate::webchat::ChatCredential::Jwt(claims))
                if !is_widget_visitor(user) && claims.sub == user => {
                duduclaw_auth::UserContext::from_claims(claims, false).ok().map(|mut ctx| {
                    ctx.origin = duduclaw_auth::acl::ContextOrigin::DashboardSession;
                    ctx
                })
            }
            _ => None,
        };
        Self { reader, sent: Default::default() }
    }

    pub(super) fn enabled(&self) -> bool { self.reader.is_some() }

    pub(super) async fn owner_questions(&self, state: &WebChatState, sid: &str, turn: &str) -> Vec<CardRef> {
        let Some(reader) = &self.reader else { return Vec::new(); };
        let Ok(store) = crate::owner_ask::store::Store::existing(&state.ctx.home_dir) else { return Vec::new(); };
        let Ok(asks) = store.chat_questions(sid) else { return Vec::new(); };
        let mut cards = Vec::new();
        for ask in asks {
            if ask.turn_id != turn || ask.delivered_surface.is_none() { continue; }
            let Some((fresh, _)) = fresh_reader(&state.ctx.home_dir, reader) else { continue; };
            if crate::owner_ask::chat::webchat_question(&state.ctx.home_dir, &state.ctx.session_manager,
                &ask.id, &fresh.user_id).await.is_err() { continue; }
            if let Some(at) = chrono::DateTime::from_timestamp_millis(ask.asked_at) {
                cards.push(CardRef { kind: CardKind::OwnerAsk, id: ask.id, at });
            }
        }
        cards
    }

    /// Tasks are read at turn completion, separately from the live approval poll.
    /// A command may return an existing assignment, whose original turn differs.
    pub(super) async fn tasks(
        &self, home: &std::path::Path, sid: &str, turn: Option<&str>,
        id: Option<&str>, cancel: &CancellationToken,
    ) -> Vec<CardRef> {
        let Some(reader) = &self.reader else { return Vec::new(); };
        if cancel.is_cancelled() { return Vec::new(); }
        let Ok(store) = crate::task_store::TaskStore::open(home) else { return Vec::new(); };
        let Ok(rows) = store.cards_for_session(sid).await else { return Vec::new(); };
        let mut refs = Vec::new();
        for (source_turn, task) in rows {
            if cancel.is_cancelled() { return Vec::new(); }
            if turn.is_some_and(|turn| source_turn.as_deref() != Some(turn))
                || id.is_some_and(|id| task.id != id) { continue; }
            let card = StoredCardRef { kind: CardKind::Task, id: task.id.clone() };
            if !card.valid() { continue; }
            let Some((fresh, _)) = fresh_reader(home, reader) else { return Vec::new(); };
            let Ok(task_reader) = crate::handlers::task_privacy::TaskReader::new(home, &fresh) else { continue; };
            if task_reader.hides(&task.assigned_to)
                || !crate::handlers::task_privacy::task_content_visible(home, &fresh, &task.id, &task.assigned_to)
            { continue; }
            let Ok(at) = chrono::DateTime::parse_from_rfc3339(&task.created_at) else { continue; };
            refs.push(CardRef { kind: card.kind, id: card.id, at: at.with_timezone(&chrono::Utc) });
        }
        if cancel.is_cancelled() { Vec::new() } else { refs }
    }

    pub(super) async fn read(
        &self, home: &std::path::Path, broker: Option<&crate::approval::ApprovalBroker>,
        sid: &str, turn: &str, cancel: &CancellationToken,
    ) -> Vec<CardRef> {
        // In particular, widgets and member keys never touch the card store.
        let Some(reader) = &self.reader else { return Vec::new(); };
        if cancel.is_cancelled() { return Vec::new(); }
        let Some(broker) = broker else { return Vec::new(); };
        let Ok(records) = broker.records_for_turn(sid, turn).await else { return Vec::new(); };
        let home = home.to_path_buf();
        let reader = reader.clone();
        let cancel = cancel.clone();
        tokio::task::spawn_blocking(move || {
            let mut refs = Vec::new();
            for record in records {
                if cancel.is_cancelled() { return Vec::new(); }
                let card = StoredCardRef { kind: CardKind::Approval, id: record.id.to_string() };
                if !card.valid() { continue; }
                let Some((fresh, department)) = fresh_reader(&home, &reader) else { return Vec::new(); };
                if !ApprovalVisibility::load(&home, &record, &fresh)
                    .may_read(&record, &fresh, department.as_deref()) { continue; }
                let Ok(at) = chrono::DateTime::parse_from_rfc3339(&record.created_at) else { continue; };
                refs.push(CardRef { kind: card.kind, id: card.id, at: at.with_timezone(&chrono::Utc) });
            }
            if cancel.is_cancelled() { Vec::new() } else { refs }
        }).await.unwrap_or_default()
    }

    pub(super) fn frames(&mut self, refs: Vec<CardRef>, conv: Option<String>) -> Vec<ChatMessage> {
        refs.into_iter().filter_map(|card| {
            self.sent.insert(card.id.clone()).then(|| ChatMessage::Card {
                conv: conv.clone().unwrap_or_default(), card,
            })
        }).collect()
    }
}

#[cfg(test)]
#[path = "run_cards_tests.rs"]
mod tests;
