//! Keep only provider references for accepted turns and acknowledged replies.
use std::{
    future::Future,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use futures_util::{StreamExt, stream};
use serde_json::Value;

use super::{GoogleChatCreds, quote};
use crate::channel_reply::ReplyContext;
use crate::channel_routes::{self, InboundRoute};
use crate::googlechat_inbox::{
    Inbox,
    thread_history::{Author, Receipt, Scope, started_after_reset},
};
use crate::runtime::ConversationTurn;

const READ_TIMEOUT: Duration = Duration::from_secs(4);
const MAX_CONTENT_BYTES: usize = 4096;

#[derive(Clone)]
pub(super) struct Receipts {
    store: Arc<Inbox>,
    home: PathBuf,
    route: InboundRoute,
    scope: Scope,
    started: Option<i64>,
}

pub(super) fn event_time(event: &Value) -> Option<i64> {
    event
        .pointer("/message/createTime")
        .or_else(|| event.get("eventTime"))
        .and_then(Value::as_str)
        .and_then(|time| chrono::DateTime::parse_from_rfc3339(time).ok())
        .and_then(|time| time.timestamp_nanos_opt())
}

impl Receipts {
    pub(super) fn new(
        store: Arc<Inbox>,
        home: &Path,
        route: InboundRoute,
        conversation: &str,
        event_time: Option<i64>,
    ) -> Option<Self> {
        let scope = Scope::new(route.account(), conversation, route.agent())?;
        Some(Self {
            store,
            home: home.into(),
            route,
            scope,
            started: event_time,
        })
    }

    pub(super) async fn record(&self, author: Author, name: &str) {
        let receipt = self.clone();
        let name = name.to_owned();
        let saved = tokio::task::spawn_blocking(move || {
            channel_routes::commit_local(&receipt.home, &receipt.route, || {
                receipt
                    .store
                    .record_thread_message(&receipt.scope, author, &name, receipt.started)
            })
        })
        .await;
        if !matches!(saved, Ok(Ok(()))) {
            tracing::warn!("Google Chat public thread receipt could not be saved");
        }
    }

    pub(super) async fn turn_lease(&self) -> Result<duduclaw_core::fs_lock::FileLockGuard, String> {
        let receipt = self.clone();
        tokio::task::spawn_blocking(move || receipt.scope.turn_lease(&receipt.home, READ_TIMEOUT))
            .await
            .map_err(|_| "Google Chat turn lock interrupted".to_owned())?
            .map_err(|_| "Google Chat turn lock unavailable".to_owned())
    }

    pub(super) async fn reset(
        &self,
        ctx: &std::sync::Arc<ReplyContext>,
        session: &str,
        compact: bool,
        lease: duduclaw_core::fs_lock::FileLockGuard,
    ) -> String {
        const REFUSED: &str = "⚠️ Could not clear shared Google Chat history. Please try again.";
        let Some(started) = self.started else {
            return REFUSED.into();
        };
        if !self.route.current(ctx).await {
            return REFUSED.into();
        }
        let ctx = ctx.clone();
        let session = session.to_owned();
        let receipt = self.clone();
        let runtime = tokio::runtime::Handle::current();
        let outcome = tokio::task::spawn_blocking(move || {
            let _lease = lease;
            runtime.block_on(async {
                let result = ctx
                    .session_manager
                    .clear_routed_history(
                        &receipt.home,
                        &receipt.route,
                        &session,
                        compact,
                        true,
                        || {
                            receipt.store.reset_thread_history(
                                &receipt.scope,
                                started,
                                Some(started),
                            )
                        },
                    )
                    .await?;
                Ok::<_, String>(match result {
                    Ok(crate::session::RoutedHistoryChange::Compressed(saved)) => {
                        Ok(format!("🗜️ Session compressed. Saved ~{saved} tokens."))
                    }
                    Ok(crate::session::RoutedHistoryChange::SharedOnly) => {
                        Ok("✅ Shared Session cleared. Starting fresh!".into())
                    }
                    Ok(crate::session::RoutedHistoryChange::Cleared) => {
                        ctx.voice_failure_notices.lock().await.remove(&session);
                        Ok("✅ Session cleared. Starting fresh!".into())
                    }
                    Err(error) => Err(error),
                })
            })
        })
        .await;
        match outcome {
            Ok(Ok(Ok(message))) => message,
            Ok(Ok(Err(_))) => "⚠️ Shared Google Chat history was cleared, but local session cleanup could not be confirmed. Send the command again to retry.".into(),
            Ok(Err(_)) => REFUSED.into(),
            Err(_) => "⚠️ The Google Chat history reset was interrupted. Send the command again to confirm.".into(),
        }
    }

    pub(super) async fn history(
        &self,
        ctx: &ReplyContext,
        creds: &GoogleChatCreds,
        session: &str,
        current: &str,
    ) -> TurnHistory {
        let mut history = TurnHistory::empty(session, self.route.agent());
        if creds.client_email() != self.route.account() || !self.route.current(ctx).await {
            return history;
        }
        let receipt = self.clone();
        let current = current.to_owned();
        let snapshot = tokio::task::spawn_blocking(move || {
            receipt.store.thread_messages(&receipt.scope, &current)
        })
        .await
        .ok()
        .and_then(Result::ok);
        let Some(snapshot) = snapshot else {
            return history;
        };
        if !started_after_reset(self.started, snapshot.cutoff) {
            return history;
        }
        let turns = recover_with(&self.scope, snapshot.receipts, |name| async move {
            quote::fetch(creds, &name).await
        })
        .await;
        let receipt = self.clone();
        let current_cutoff =
            tokio::task::spawn_blocking(move || receipt.store.thread_cutoff(&receipt.scope))
                .await
                .ok()
                .and_then(Result::ok);
        if current_cutoff == Some(snapshot.cutoff) && self.route.current(ctx).await {
            history.turns = turns;
            history.buffer_window = self.started.map(|started| {
                (
                    started.div_euclid(1_000_000_000),
                    snapshot.cutoff.map(|cutoff| cutoff.div_euclid(1_000_000)),
                )
            });
        }
        history
    }
}

pub(super) struct TurnHistory {
    session: String,
    employee: String,
    turns: Vec<ConversationTurn>,
    buffer_window: Option<(i64, Option<i64>)>,
}

impl TurnHistory {
    pub(super) fn empty(session: &str, employee: &str) -> Self {
        Self {
            session: session.into(),
            employee: employee.into(),
            turns: Vec::new(),
            buffer_window: None,
        }
    }

    pub(super) fn buffer_window(&self) -> Option<(i64, Option<i64>)> {
        self.buffer_window
    }
}

tokio::task_local! {
    pub(super) static OUTBOUND: Option<Receipts>;
    pub(super) static INBOUND: Option<TurnHistory>;
}

pub(crate) fn current_history(session: &str, employee: &str) -> Option<Vec<ConversationTurn>> {
    INBOUND
        .try_with(|source| {
            source
                .as_ref()
                .filter(|source| source.session == session && source.employee == employee)
                .map(|source| source.turns.clone())
        })
        .ok()
        .flatten()
}

async fn recover_with<F, Fut>(scope: &Scope, refs: Vec<Receipt>, fetch: F) -> Vec<ConversationTurn>
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = Option<Value>>,
{
    let fetch = &fetch;
    let requests = stream::iter(refs.into_iter().enumerate())
        .map(|(index, receipt)| async move {
            let body = fetch(receipt.name.clone()).await?;
            let text = scope.verified_text(&receipt, &body)?;
            let text = crate::chat_link_intercept::context_text(text);
            let text = if crate::approval::chat_admin::step_up::dm_totp::code_shaped(text.trim()) {
                "[驗證碼已隱藏]".to_owned()
            } else {
                duduclaw_security::credential_detect::mask(text)
            };
            let role = match receipt.author {
                Author::Member => "user",
                Author::Employee => "assistant",
            };
            Some((
                index,
                ConversationTurn {
                    role: role.into(),
                    content: duduclaw_core::truncate_bytes(&text, MAX_CONTENT_BYTES).to_owned(),
                    trusted_notice: false,
                },
            ))
        })
        .buffer_unordered(4);
    let mut rows = Vec::new();
    tokio::pin!(requests);
    let _ = tokio::time::timeout(READ_TIMEOUT, async {
        while let Some(row) = requests.next().await {
            rows.extend(row);
        }
    })
    .await;
    // The database supplies the newest references first. Parallel reads
    // may complete in any order; restore the original conversation order.
    rows.sort_unstable_by_key(|(index, _)| std::cmp::Reverse(*index));
    rows.into_iter().map(|(_, turn)| turn).collect()
}

pub(super) async fn record_delivery(name: &str) {
    if let Some(receipt) = OUTBOUND.try_with(Clone::clone).ok().flatten() {
        receipt.record(Author::Employee, name).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_time_prefers_message_and_preserves_provider_precision() {
        let older = serde_json::json!({
            "eventTime": "2026-12-16T10:00:01Z",
            "message": {"createTime": "2026-12-16T10:00:00.000000001Z"},
        });
        let newer = serde_json::json!({
            "eventTime": "2026-12-16T10:00:00.000000002Z",
        });
        assert_eq!(event_time(&newer).unwrap() - event_time(&older).unwrap(), 1);
        assert!(event_time(&serde_json::json!({})).is_none());
    }

    #[tokio::test]
    async fn rm246_public_thread_history_loads_visible_exchanges_in_order() {
        let scope = Scope::new(
            "app@test.invalid",
            "googlechat:spaces/ROOM:thread:spaces/ROOM/threads/topic",
            "worker",
        )
        .unwrap();
        let refs = [
            ("private", Author::Employee),
            ("answer", Author::Employee),
            ("gone", Author::Member),
            ("question", Author::Member),
        ]
        .into_iter()
        .map(|(id, author)| Receipt {
            name: format!("spaces/ROOM/messages/{id}"),
            author,
        })
        .collect();
        let history = recover_with(&scope, refs, |name| async move {
            let id = name.rsplit('/').next()?;
            let mut body = serde_json::json!({
                "name": name, "thread":{"name":"spaces/ROOM/threads/topic"},
                "sender":{"type": "BOT"}, "text":"Public reply",
            });
            match id {
                "gone" => return None,
                "question" => {
                    body["sender"]["type"] = "HUMAN".into();
                    body["text"] = "Public question".into();
                }
                "private" => body["privateMessageViewer"] = serde_json::json!({"name":"users/42"}),
                _ => (),
            }
            Some(body)
        })
        .await;
        assert_eq!(
            history
                .iter()
                .map(|turn| (turn.role.as_str(), turn.content.as_str()))
                .collect::<Vec<_>>(),
            [("user", "Public question"), ("assistant", "Public reply")],
        );
        INBOUND
            .scope(
                Some(TurnHistory {
                    session: "session".into(),
                    employee: "worker".into(),
                    turns: history,
                    buffer_window: None,
                }),
                async {
                    assert_eq!(current_history("session", "worker").unwrap().len(), 2);
                    assert!(current_history("session", "sales").is_none());
                    assert!(current_history("different-session", "worker").is_none());
                },
            )
            .await;
    }
}
