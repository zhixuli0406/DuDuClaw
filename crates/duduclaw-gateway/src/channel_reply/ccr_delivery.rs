use super::*;

/// O-4→O-3 wiring: strip an O-4 `<system_operator_pending>` marker (if
/// present) out of `raw` and map it to an O-3 chat-artifact
/// (`os_operator::marker_to_artifact`). Called from BOTH funnel points below
/// (`build_guarded_reply_for_agent` / `build_guarded_reply_with_session`)
/// — the only two places `build_reply_with_session_inner`'s raw text is ever
/// consumed — so the tag is stripped before ANY channel sees the reply text,
/// regardless of whether that channel's caller asks for the artifact half.
/// `os_operator::strip_system_operator_pending_tag` is fail-open (returns the
/// input unchanged when no tag is present), so this is a no-op on the
/// overwhelming majority of replies that never went through O-4 at all.
pub(crate) fn strip_operator_pending_marker(raw: &str) -> (String, Option<serde_json::Value>) {
    let (stripped, marker) = crate::os_operator::strip_system_operator_pending_tag(raw);
    let artifact = marker
        .as_ref()
        .and_then(crate::os_operator::marker_to_artifact);
    (stripped, artifact)
}

/// Returned when a source lease cannot be retained through reply delivery.
pub const CCR_DELIVERY_REFUSED_TEXT: &str =
    "The source changed before this reply could be sent. Please try again.";

/// Returned to callers that have nowhere to hold a delivery lease at all
/// (the legacy string-only builders — today only the ACP/A2A bridge).
///
/// The source has NOT necessarily changed here, so the wording must not claim
/// it did: retrying on the same transport would only produce the same answer
/// and the same refusal.
pub const CCR_LEASE_UNSUPPORTED_TEXT: &str =
    "此回覆用到受保護來源，目前的 ACP 通道無法保留交付租約，因此不予輸出。請改用支援租約的通道（Telegram／Slack／Discord／WebChat 等）再試一次。";

tokio::task_local! {
    /// One channel turn's CCR delivery gate. Scoped by the guarded reply
    /// builders around `build_reply_with_session_inner`, so work the inner
    /// pipeline persists or schedules BEFORE the lease is rechecked can be
    /// undone (or never started) when delivery is refused.
    ///
    /// Absent for non-channel callers, which keep the previous behaviour.
    pub(super) static CCR_TURN_DELIVERY: Arc<CcrTurnDelivery>;
}

/// WebChat keeps the live authority and persisted user-row acknowledgement
/// inside the pipeline, including early knowledge-only replies.
#[derive(Clone)]
pub(crate) struct WebChatTurnDelivery {
    pub state: Arc<crate::webchat::WebChatState>,
    pub user: String,
    pub client_msg_id: String,
    pub accepted: tokio::sync::mpsc::Sender<(String, i64)>,
    pub refused: Arc<std::sync::atomic::AtomicBool>,
}

tokio::task_local! {
    pub(crate) static WEBCHAT_TURN_DELIVERY: WebChatTurnDelivery;
    /// Original client messages of a merged dispatch, in arrival order.
    pub(crate) static WEBCHAT_ORIGINAL_MESSAGES: Vec<(String, String)>;
}

pub(super) async fn webchat_commit_allowed(agent: &str) -> bool {
    let Ok(turn) = WEBCHAT_TURN_DELIVERY.try_with(Clone::clone) else { return true; };
    if turn.refused.load(std::sync::atomic::Ordering::SeqCst) { return false; }
    if turn.state.authorize_target(&turn.user, agent, true).await.is_err() {
        turn.refused.store(true, std::sync::atomic::Ordering::SeqCst);
        return false;
    }
    true
}

/// Persist the turn's assistant reply, bound to the session row the turn
/// started in (`generation`, see `SessionManager::turn_generation`). When a
/// user cleared that conversation during the turn the write is dropped
/// (`session::is_cleared_during_turn`); a WebChat turn is then refused as a
/// whole, so the staged-row fallback (`GuardedReply::persist_webchat`) cannot
/// write the reply into the fresh conversation either.
pub(super) async fn append_turn_assistant(
    sessions: &SessionManager, sid: &str, text: &str, tokens: u32, generation: Option<&str>,
) -> duduclaw_core::error::Result<i64> {
    // Resolve queued host notices after tool effect scopes have ended, before
    // persistence. The ticket stays in its notice cell; only fixed text is saved.
    let notice = crate::google_authorization_requests::turn::NOTICE.try_with(Clone::clone).ok();
    let history = if let Some(notice) = notice {
        crate::google_authorization_requests::turn::flush(&notice).await;
        let history = notice.lock().ok().and_then(|notice| notice.text.as_ref().filter(|text|
            crate::google_authorization_requests::render::ticket_url(text).is_some())
            .map(|_| crate::google_authorization_requests::render::history_text(text)));
        history
    } else { None };
    let text = history.as_deref().unwrap_or(text);
    let pending = WEBCHAT_TURN_DELIVERY.try_with(|_| ()).is_ok() || crate::owner_ask::chat::rpc_turn();
    let result = sessions
        .append_delivery_message_in(sid, "assistant", text, tokens, None, pending, generation)
        .await;
    if let Err(e) = &result {
        if crate::session::is_cleared_during_turn(e) {
            let _ = WEBCHAT_TURN_DELIVERY
                .try_with(|turn| turn.refused.store(true, std::sync::atomic::Ordering::SeqCst));
        }
    }
    result
}

/// Per-turn record of everything that must not outlive a refused CCR delivery.
pub(crate) struct CcrTurnDelivery {
    /// Sensitive capabilities are kept out of the raw/output pipeline entirely.
    sensitive_notice: std::sync::Mutex<Option<SensitiveDelivery>>,
    /// `(session_id, row id)` of the assistant message already persisted by
    /// `build_reply_with_session_inner`.
    pub(super) assistant_message: std::sync::Mutex<Option<(String, i64)>>,
    /// Deferred work (today: conversation distillation) waiting for the
    /// delivery verdict.
    pub(super) waiters: std::sync::Mutex<Vec<tokio::sync::oneshot::Sender<bool>>>,
    /// One verdict per turn. A guarded reply publishes it when it is dropped
    /// (send finished) or as soon as a recheck loses the lease, whichever
    /// comes first — never twice.
    pub(super) settled: std::sync::atomic::AtomicBool,
    /// RM-173: the turn generation (`created_at` of the session row the turn
    /// started in), recorded once the turn ensured its session. `None`: not
    /// recorded (an early reply path) — writes are then unbound as before.
    pub(super) turn_generation: std::sync::Mutex<Option<String>>,
    /// Failed turns persist only their fixed notice; diagnostic text is live-only.
    pub(super) failure_notice_only: std::sync::atomic::AtomicBool,
    /// No employee answers this turn: its fixed notice is delivered live
    /// only. No session exists and none is created, so nothing is stored.
    pub(super) no_responder_notice: std::sync::atomic::AtomicBool,
    /// Host-authored routing guidance with no employee data or stored reply.
    pub(super) route_notice_only: std::sync::atomic::AtomicBool,
    /// RM-191: the exact raw fixed notice (injection block, failsafe,
    /// breaker, killswitch, budget, redaction refusal) the pipeline returned
    /// before it ensured its session (`mark_live_only_notice`). It still goes
    /// through the whole output pipeline (contract, sanitising, language);
    /// it only skips secret restore.
    fixed_notice_raw: std::sync::Mutex<Option<String>>,
    /// RM-191: the FINAL text of that notice, after the output pipeline —
    /// the only text that may be delivered live without a stored row
    /// (`bind_live_only_notice`). Persistence only: WebChat stores it as
    /// the assistant row when the conversation already exists, and
    /// otherwise delivers it live only.
    live_only_notice: std::sync::Mutex<Option<String>>,
    /// Set by `GuardedReply::persist_webchat` when that notice found no
    /// session row: nothing was staged, so publication is live only.
    live_only_unstored: std::sync::atomic::AtomicBool,
    cleanup: Option<DeliveryCleanup>,
    published: std::sync::atomic::AtomicBool,
}

type DeliveryCleanup = Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<Result<(), String>>>>>;

tokio::task_local! {
    static DELIVERY_CLEANUP: DeliveryCleanup;
}

impl Default for CcrTurnDelivery {
    fn default() -> Self {
        Self {
            sensitive_notice: Default::default(),
            assistant_message: Default::default(),
            waiters: Default::default(),
            settled: Default::default(),
            turn_generation: Default::default(),
            failure_notice_only: Default::default(),
            no_responder_notice: Default::default(),
            route_notice_only: Default::default(),
            fixed_notice_raw: Default::default(),
            live_only_notice: Default::default(),
            live_only_unstored: Default::default(),
            cleanup: DELIVERY_CLEANUP.try_with(Clone::clone).ok(),
            published: Default::default(),
        }
    }
}

/// Deliberately neither serializable nor Debug: transport-only capability.
pub(super) enum SensitiveDelivery {
    GoogleAuthorizationLink(String),
}

pub(super) fn mark_authorization_link(text: String) {
    let _ = CCR_TURN_DELIVERY.try_with(|delivery| {
        *delivery.sensitive_notice.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(SensitiveDelivery::GoogleAuthorizationLink(text));
    });
}

/// Keep the session FIFO occupied until cancellation's spawned row revocations
/// finish. Guards capture the collector at construction, before their task-local
/// scope can be dropped. Other channel callers retain their existing behavior.
pub(crate) async fn with_delivery_cleanup<F: std::future::Future>(future: F) -> (F::Output, Result<(), String>) {
    let jobs: DeliveryCleanup = Arc::new(std::sync::Mutex::new(Vec::new()));
    use futures_util::FutureExt;
    // Drop unwinding guards inside the collector scope, then join revocations
    // before rethrowing to the turn supervisor and releasing its FIFO ticket.
    let result = DELIVERY_CLEANUP.scope(jobs.clone(),
        std::panic::AssertUnwindSafe(future).catch_unwind()).await;
    let pending = std::mem::take(&mut *jobs.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
    let mut cleanup = Ok(());
    for job in pending {
        match job.await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => cleanup = Err(error),
            Err(error) => cleanup = Err(error.to_string()),
        }
    }
    match result {
        Ok(result) => (result, cleanup),
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

impl CcrTurnDelivery {
    pub(super) fn take_sensitive_notice(&self) -> Option<SensitiveDelivery> {
        self.sensitive_notice.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()
    }

    pub(super) fn waits_for_turn_delivery(&self) -> bool {
        self.cleanup.is_some()
    }

    /// RM-191: `raw` is exactly the fixed notice the pipeline marked
    /// ([`mark_live_only_notice`]) before it ensured its session. Such a
    /// notice skips secret restore only (it has no placeholders); contract,
    /// sanitising and language normalisation still apply.
    pub(super) fn marked_fixed_notice(&self, raw: &str) -> bool {
        self.fixed_notice_raw.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_deref() == Some(raw)
    }

    /// RM-191: bind the live-only marker to the FINAL text the output
    /// pipeline produced for a marked fixed notice (the contract's
    /// replacement when it blocked the notice). Only this exact text may
    /// skip storage on a brand-new WebChat conversation. Blank text
    /// (deliberate silence, an emptied reply) is not bound.
    pub(super) fn bind_live_only_notice(&self, final_text: &str) {
        if final_text.trim().is_empty() {
            return;
        }
        *self.live_only_notice.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(final_text.to_owned());
    }

    pub(super) fn live_only_text(&self) -> Option<String> {
        self.live_only_notice.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    pub(super) fn subscribe(&self) -> tokio::sync::oneshot::Receiver<bool> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.waiters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(tx);
        rx
    }

    /// Synchronous half of [`Self::settle`]: publish the verdict to deferred
    /// work exactly once and hand back the assistant row that a refusal must
    /// erase. Idempotent — the second caller gets `None`.
    pub(super) fn publish(&self, delivered: bool) -> Option<(String, i64)> {
        let delivered = delivered && (!self.waits_for_turn_delivery()
            || self.published.load(std::sync::atomic::Ordering::SeqCst));
        if self
            .settled
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            return None;
        }
        let waiters = std::mem::take(
            &mut *self
                .waiters
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for waiter in waiters {
            // A dropped receiver is normal (the spawned task may be gone).
            let _ = waiter.send(delivered);
        }
        if delivered {
            return None;
        }
        self.assistant_message
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }

    /// Publish the verdict and, when the reply was refused, erase the
    /// source-derived assistant message this turn already committed.
    pub(super) async fn settle(&self, session_mgr: &Arc<SessionManager>, delivered: bool) {
        let Some(row) = self.publish(delivered) else { return; };
        if let Some(done) = self.start_revocation(session_mgr.clone(), row) {
            // The owned job remains in the cleanup collector if this waiter is
            // dropped while waiting for a pooled database connection.
            let _ = done.await;
        }
    }

    fn start_revocation(
        &self, session_mgr: Arc<SessionManager>, (session_id, message_id): (String, i64),
    ) -> Option<tokio::sync::oneshot::Receiver<()>> {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            warn!(session_id, message_id,
                "CCR delivery refused but no runtime remains to revoke the assistant turn");
            return None;
        };
        let (done, completed) = tokio::sync::oneshot::channel();
        let task = handle.spawn(async move {
            let result = session_mgr.revoke_message(&session_id, message_id, CCR_DELIVERY_REFUSED_TEXT).await;
            let result = match result {
                Ok(true) => {
                    warn!(session_id, message_id, "CCR delivery refused — assistant turn revoked from session history");
                    Ok(())
                }
                Ok(false) => Ok(()),
                Err(error) => {
                    warn!(session_id, message_id, %error, "CCR assistant revocation failed");
                    Err(error.to_string())
                }
            };
            let _ = done.send(());
            result
        });
        if let Some(cleanup) = &self.cleanup {
            cleanup.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(task);
        }
        Some(completed)
    }

}

/// Remember the assistant row this turn just persisted so a later CCR refusal
/// can revoke it. No-op outside a guarded reply.
pub(super) fn record_turn_assistant_message(session_id: &str, message_id: i64) {
    let _ = CCR_TURN_DELIVERY.try_with(|delivery| {
        *delivery
            .assistant_message
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some((session_id.to_owned(), message_id));
    });
}

/// RM-173: remember the turn generation so a later staged-reply write
/// (`GuardedReply::persist_webchat`) is bound to the row the turn started
/// in. No-op outside a guarded reply.
pub(super) fn record_turn_generation(generation: Option<&str>) {
    if let Some(generation) = generation {
        let _ = OUTBOUND_TURN_GENERATION.try_with(|outbound| outbound.set(generation.to_owned()));
    }
    let _ = CCR_TURN_DELIVERY.try_with(|delivery| {
        *delivery
            .turn_generation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = generation.map(str::to_owned);
    });
}

tokio::task_local! {
    /// Publish the core turn's session generation to an adapter callback
    /// that may be invoked outside this task.
    pub(crate) static OUTBOUND_TURN_GENERATION: std::sync::Arc<std::sync::OnceLock<String>>;
}

/// The turn answers with the fixed no-responder notice before any session
/// exists: deliver it live, never store it. No-op outside a guarded reply.
pub(super) fn mark_no_responder_notice() {
    let _ = CCR_TURN_DELIVERY.try_with(|delivery| {
        delivery.no_responder_notice.store(true, std::sync::atomic::Ordering::SeqCst);
    });
}

pub(super) fn mark_route_notice_only() {
    let _ = CCR_TURN_DELIVERY.try_with(|delivery| {
        delivery.route_notice_only.store(true, std::sync::atomic::Ordering::SeqCst);
    });
}

/// RM-191: the pipeline answers with this exact fixed `text` before it
/// ensured its session. This marks the RAW text only. The guarded builders
/// still run it through the output pipeline (contract, sanitising, language
/// normalisation; no secret restore) and then bind the FINAL text
/// ([`CcrTurnDelivery::bind_live_only_notice`]). That final text is
/// delivered live with nothing stored on a brand-new WebChat conversation,
/// and is stored as the assistant row in an existing one, as before. The
/// marker controls persistence only, never what is delivered. Blank text is
/// not marked. No-op outside a guarded reply.
pub(super) fn mark_live_only_notice(text: &str) {
    if text.trim().is_empty() {
        return;
    }
    let _ = CCR_TURN_DELIVERY.try_with(|delivery| {
        *delivery.fixed_notice_raw.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(text.to_owned());
    });
}

/// Subscribe to this turn's CCR delivery verdict. `None` means no gate is in
/// scope (non-channel caller) — callers then keep their previous behaviour.
pub(super) fn ccr_delivery_verdict() -> Option<tokio::sync::oneshot::Receiver<bool>> {
    CCR_TURN_DELIVERY
        .try_with(|delivery| delivery.subscribe())
        .ok()
}

/// The turn-scoped rollback handle a guarded reply keeps so a revocation
/// observed *during* delivery reaches the same undo path a build-time
/// refusal takes (`CcrTurnDelivery::settle` → `SessionManager::revoke_message`
/// plus the distillation verdict). Only attached when the turn actually holds
/// a CCR lease; a lease-free turn settles at build time as before.
#[derive(Clone)]
pub(super) struct TurnRollback {
    pub(super) delivery: Arc<CcrTurnDelivery>,
    pub(super) session_mgr: Arc<SessionManager>,
}

impl std::fmt::Debug for TurnRollback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TurnRollback")
    }
}

/// Own rollback before the raw pipeline has produced a `GuardedReply`.
/// Cancellation can happen after the assistant row was persisted but while
/// citations, thinking metadata, restoration or the contract are still awaited.
pub(super) struct TurnBuildRollback(Option<TurnRollback>);

impl TurnBuildRollback {
    pub(super) fn new(delivery: Arc<CcrTurnDelivery>, session_mgr: Arc<SessionManager>) -> Self {
        Self(Some(TurnRollback { delivery, session_mgr }))
    }

    pub(super) fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for TurnBuildRollback {
    fn drop(&mut self) {
        if let Some(rollback) = self.0.take() {
            rollback.settle_on_drop(false);
        }
    }
}

impl TurnRollback {
    /// Shared synchronous verdict plus asynchronous row rollback for both
    /// raw-pipeline cancellation and a guarded reply's final delivery verdict.
    fn settle_on_drop(self, delivered: bool) {
        let Some((session_id, message_id)) = self.delivery.publish(delivered) else {
            return;
        };
        self.delivery.start_revocation(self.session_mgr, (session_id, message_id));
    }
}

/// A channel reply that owns every CCR source lease used to form its answer.
/// Keep this value alive until the final channel send has completed.
///
/// Every adapter rechecks `still_valid` immediately before each outbound
/// segment; WebChat additionally rechecks after its send. So the guarantee
/// this type actually provides is "nothing is sent after a revocation is
/// observed", not "every send is bracketed by two checks".
///
/// Revalidation is async on purpose: one guard chain opens three to four
/// SQLite connections (and wiki-backed sources also read files), which must
/// never run on a tokio worker thread. Any recheck that loses the lease also
/// rolls the turn back — adapters do not have to do anything beyond the
/// `still_valid` call they already make.
pub struct GuardedReply {
    /// Persisted assistant row, absent for live-only or refused replies.
    pub stored_message_id: Option<i64>,
    pub text: String,
    /// Present only for sensitive delivery: the output pipeline's ticket-free
    /// text. Every durable fallback must use this instead of transport text.
    history_text: Option<String>,
    pub artifact: Option<serde_json::Value>,
    /// The employee that answered (absent when the turn never resolved one,
    /// e.g. a refused delivery).
    pub answered_by: Option<crate::trigger_route::AnsweredBy>,
    /// Knowledge-base sources the reply cites (WebChat shows them; messaging
    /// apps already carry them as a text footer).
    pub citations: Vec<duduclaw_knowledge::cite::CitationRef>,
    pub(super) guards: Vec<duduclaw_llm::CcrDeliveryGuards>,
    /// True when the lease was already lost when this value was built, so the
    /// turn's persisted side effects must be rolled back.
    pub(super) refused: bool,
    pub(super) rollback: Option<TurnRollback>,
    /// Set by the first recheck that observes a lost lease (or by a legacy
    /// conversion that withholds the answer). Latches: once the turn is known
    /// not to have been delivered, no later check may report otherwise.
    pub(super) revoked: Arc<std::sync::atomic::AtomicBool>,
}

impl std::fmt::Debug for GuardedReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GuardedReply")
            .field("stored_message_id", &self.stored_message_id)
            .field("text", &self.history_text.as_deref().unwrap_or(&self.text))
            .field("artifact", &self.artifact)
            .field("answered_by", &self.answered_by)
            .field("citations", &self.citations)
            .field("guards", &self.guards)
            .field("refused", &self.refused)
            .field("rollback", &self.rollback)
            .field("revoked", &self.revoked).finish()
    }
}

/// Read-only source fence for the socket writer; refusal latches on the owning reply.
#[derive(Clone)]
pub(crate) struct ReplyDeliveryFence {
    cancel: Option<tokio_util::sync::CancellationToken>,
    guards: Vec<duduclaw_llm::CcrDeliveryGuards>,
    revoked: Arc<std::sync::atomic::AtomicBool>,
    /// Set (with `revoked`) when the socket writer withheld a frame only
    /// because the ACL fence's wait budget ran out: no byte was written.
    contended: Arc<std::sync::atomic::AtomicBool>,
}

impl ReplyDeliveryFence {
    #[cfg(test)]
    pub(crate) fn test_live() -> Self {
        Self { cancel: None, guards: Vec::new(), revoked: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            contended: Arc::new(std::sync::atomic::AtomicBool::new(false)) }
    }

    /// Fence for a fixed, content-free notice that holds no source lease: the
    /// writer still applies every account, ACL generation and policy fence.
    /// Never use it for reply content.
    pub(crate) fn content_free() -> Self {
        Self { cancel: None, guards: Vec::new(), revoked: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            contended: Arc::new(std::sync::atomic::AtomicBool::new(false)) }
    }

    pub(crate) fn refuse(&self) {
        self.revoked.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Refuse, recording that the only cause was ACL fence contention.
    pub(crate) fn refuse_contended(&self) {
        self.contended.store(true, std::sync::atomic::Ordering::SeqCst);
        self.refuse();
    }

    /// True when a frame under this fence was withheld for contention.
    pub(crate) fn was_contended(&self) -> bool {
        self.contended.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub(crate) fn for_turn(mut self, cancel: &tokio_util::sync::CancellationToken) -> Self {
        self.cancel = Some(cancel.clone());
        self
    }

    pub(crate) fn latched_valid(&self) -> bool {
        if self.cancel.as_ref().is_some_and(|cancel| cancel.is_cancelled()) { self.refuse(); }
        !self.revoked.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub(crate) async fn valid(&self) -> bool {
        use std::sync::atomic::Ordering;
        if self.cancel.as_ref().is_some_and(|cancel| cancel.is_cancelled()) { self.refuse(); }
        if self.revoked.load(Ordering::SeqCst) { return false; }
        let guards = self.guards.clone();
        let valid = tokio::task::spawn_blocking(move || guards.iter()
            .all(duduclaw_llm::CcrDeliveryGuards::still_valid_blocking)).await.unwrap_or(false);
        if !valid { self.revoked.store(true, Ordering::SeqCst); }
        if self.cancel.as_ref().is_some_and(|cancel| cancel.is_cancelled()) { self.refuse(); }
        valid && !self.revoked.load(Ordering::SeqCst)
    }
}

impl GuardedReply {
    pub(crate) fn route_refused() -> Self {
        let mut reply = Self::refused();
        reply.text.clear();
        reply
    }

    pub(crate) fn delivery_fence(&self) -> ReplyDeliveryFence {
        ReplyDeliveryFence { cancel: None, guards: self.guards.clone(), revoked: self.revoked.clone(),
            contended: Arc::new(std::sync::atomic::AtomicBool::new(false)) }
    }

    pub(super) async fn new(
        text: String,
        artifact: Option<serde_json::Value>,
        guards: Vec<duduclaw_llm::CcrDeliveryGuards>,
        rollback: Option<TurnRollback>,
    ) -> Self {
        let reply = Self {
            stored_message_id: None,
            text,
            history_text: None,
            artifact,
            answered_by: None,
            citations: Vec::new(),
            guards,
            refused: false,
            rollback,
            revoked: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        // Declared after `reply` so cancellation publishes refusal before
        // `reply`'s ordinary Drop could publish successful delivery.
        let mut building = TurnBuildRollback(reply.rollback.clone());
        if reply.still_valid().await {
            building.disarm();
            return reply;
        }
        // `still_valid` already ran the rollback; drop the handle so the
        // refusal value below does not publish a second verdict.
        drop(reply);
        Self::refused()
    }

    pub(super) fn with_sensitive_delivery(mut self, notice: Option<SensitiveDelivery>) -> Self {
        if self.refused { return self; }
        if let Some(SensitiveDelivery::GoogleAuthorizationLink(text)) = notice {
            let live = format!("{}\n\n{text}", self.text);
            self.history_text = Some(std::mem::replace(&mut self.text, live));
        }
        self
    }

    /// Attach the answering employee.
    pub(super) fn with_answered_by(mut self, who: Option<crate::trigger_route::AnsweredBy>) -> Self {
        self.answered_by = who;
        self
    }

    /// Attach the cited knowledge sources.
    pub(super) fn with_citations(mut self, cited: Vec<duduclaw_knowledge::cite::CitationRef>) -> Self {
        self.citations = cited;
        self
    }

    pub(super) fn refused() -> Self {
        Self {
            stored_message_id: None,
            text: CCR_DELIVERY_REFUSED_TEXT.to_string(),
            history_text: None,
            artifact: None,
            answered_by: None,
            citations: Vec::new(),
            guards: Vec::new(),
            refused: true,
            rollback: None,
            revoked: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        }
    }

    /// Revalidate every lease off the async reactor. A lost lease is latched
    /// and rolled back here, so a caller that only checks this before each
    /// outbound segment gets the undo for free.
    pub async fn still_valid(&self) -> bool {
        use std::sync::atomic::Ordering;
        if self.revoked.load(Ordering::SeqCst) {
            return false;
        }
        let live = if self
            .guards
            .iter()
            .all(duduclaw_llm::CcrDeliveryGuards::is_empty)
        {
            true
        } else {
            let guards = self.guards.clone();
            let check =
                move || guards.iter().all(duduclaw_llm::CcrDeliveryGuards::still_valid_blocking);
            match tokio::runtime::Handle::try_current() {
                // A panicked or cancelled revalidation fails closed.
                Ok(_) => tokio::task::spawn_blocking(check).await.unwrap_or(false),
                Err(_) => check(),
            }
        };
        if !live {
            self.revoke_turn().await;
        }
        live
    }

    /// Sync revalidation for the few callbacks that cannot be async (the
    /// `office_docs::DeliveryCheck` hook). It latches a lost lease but cannot
    /// run `revoke_message().await`; the rollback then happens at the next
    /// async recheck or when this value is dropped.
    pub fn still_valid_blocking(&self) -> bool {
        use std::sync::atomic::Ordering;
        if self.revoked.load(Ordering::SeqCst) {
            return false;
        }
        let live = self
            .guards
            .iter()
            .all(duduclaw_llm::CcrDeliveryGuards::still_valid_blocking);
        if !live {
            self.revoked.store(true, Ordering::SeqCst);
        }
        live
    }

    /// Mark an undelivered reply before dropping it; Drop schedules revocation
    /// in the cleanup collector even when the turn future is cancelled.
    pub(crate) fn refuse_delivery(&self) {
        self.revoked.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// No employee answered this turn: it carries the fixed no-responder
    /// notice (`mark_no_responder_notice`), delivered live only.
    pub(crate) fn no_responder_notice(&self) -> bool {
        self.rollback.as_ref().is_some_and(|rollback|
            rollback.delivery.no_responder_notice.load(std::sync::atomic::Ordering::SeqCst))
    }

    /// RM-191: `Ok(true)` when `text` is exactly this turn's live-only fixed
    /// notice and `sid` has no session row yet (a brand-new conversation):
    /// nothing is staged and publication is live only. A sensitive delivery
    /// also takes this path with its separately retained safe history text.
    /// `Ok(false)` sends
    /// every other case (no marker, other text, an existing conversation)
    /// down the ordinary staging path. A failed lookup refuses.
    async fn live_only_without_session(
        &self, sessions: &SessionManager, sid: &str, text: &str, delivery: &CcrTurnDelivery,
    ) -> Result<bool, ()> {
        if self.history_text.is_none() && delivery.live_only_text().as_deref() != Some(text) {
            return Ok(false);
        }
        match sessions.turn_generation(sid).await {
            Ok(None) => {
                delivery.live_only_unstored.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(true)
            }
            Ok(Some(_)) => Ok(false),
            Err(error) => {
                warn!(session_id = sid, %error, "WebChat fixed notice: session lookup failed");
                self.refuse_delivery();
                Err(())
            }
        }
    }

    async fn check_notice_incarnation(&self, sessions: &SessionManager, sid: &str, delivery: &CcrTurnDelivery) -> Result<(), ()> {
        let generation = delivery.turn_generation.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        sessions.check_delivery_incarnation(sid, generation.as_deref()).await.map_err(|error| {
            warn!(session_id = sid, %error, "WebChat notice incarnation check failed");
            self.refuse_delivery();
        })
    }

    /// Stage a hidden durable row before live fan-out. Some early reply paths
    /// (and a failed pipeline append) have no assistant row. Record those here;
    /// publication waits for the final authority fence.
    pub(crate) async fn persist_webchat(
        &self, sessions: &Arc<SessionManager>, sid: &str, text: &str,
    ) -> Result<(), ()> {
        let text = self.history_text.as_deref().unwrap_or(text);
        if !self.still_valid().await { return Err(()); }
        let Some(rollback) = &self.rollback else {
            self.refuse_delivery();
            return Err(());
        };
        if rollback.delivery.no_responder_notice.load(std::sync::atomic::Ordering::SeqCst) {
            // No session row exists (or may be created): nothing to stage.
            // Only the fixed notice itself may take this path.
            if !is_no_responder_notice(text) {
                self.refuse_delivery();
                return Err(());
            }
            return Ok(());
        }
        if self.live_only_without_session(sessions, sid, text, &rollback.delivery).await? {
            return Ok(());
        }
        if rollback.delivery.failure_notice_only.load(std::sync::atomic::Ordering::SeqCst) {
            return self.check_notice_incarnation(sessions, sid, &rollback.delivery).await;
        }
        let existing = rollback.delivery.assistant_message.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        match existing {
            Some((stored_sid, _)) if stored_sid == sid => {}
            Some(_) => { self.refuse_delivery(); return Err(()); }
            None => {
                // RM-173: bound to the row the turn started in, like the
                // pipeline's own append — a `/new` during the turn drops
                // this write instead of landing it in the fresh conversation.
                let generation = rollback.delivery.turn_generation.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner).clone();
                let id = sessions
                    .append_delivery_message_in(sid, "assistant", text, 0, None, true, generation.as_deref())
                    .await
                    .map_err(|error| {
                        warn!(session_id = sid, %error, "WebChat durable reply commit failed");
                        self.refuse_delivery();
                    })?;
                *rollback.delivery.assistant_message.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((sid.into(), id));
            }
        }
        if !self.still_valid().await { return Err(()); }
        Ok(())
    }

    /// Read the delivery-owned row, including a row staged by persist_webchat.
    /// The earlier stored_message_id snapshot may predate that fallback.
    pub(crate) fn assistant_row(&self) -> Option<(String, i64)> {
        if self.refused || self.revoked.load(std::sync::atomic::Ordering::SeqCst) { return None; }
        self.rollback.as_ref()?.delivery.assistant_message.lock().ok()?.clone()
    }

    /// Persist only a successfully published, authenticated WebChat turn.
    pub(crate) async fn persist_process(
        &self, home: &std::path::Path, sessions: &SessionManager, sid: &str,
        widget: bool, process: Option<serde_json::Value>,
    ) {
        if widget || !crate::thinking::policy::is_webchat_session(sid)
            || !crate::thinking::policy::ThinkingConfig::from_home(home).persist
            || !crate::thinking::redaction_for_display(home).permits_process()
            || !self.still_valid().await { return; }
        if !self.rollback.as_ref().is_some_and(|r| r.delivery.published.load(std::sync::atomic::Ordering::SeqCst)) { return; }
        let Some((stored_sid, id)) = self.assistant_row() else { return; };
        if stored_sid != sid { return; }
        let Some(process) = process.filter(|p| p["items"].as_array().is_some_and(|items| !items.is_empty())) else { return; };
        let Ok(json) = serde_json::to_string(&process) else { return; };
        // The delivery/serialization work above may outlive a hot reload.
        if !crate::thinking::redaction_for_display(home).permits_process() { return; }
        if let Err(error) = sessions.set_message_process_checked(sid, id, &json, || {
            crate::thinking::redaction_for_display(home).permits_process()
                && crate::thinking::policy::ThinkingConfig::from_home(home).persist
        }).await {
            warn!(session_id = sid, %error, "WebChat process persistence failed");
        }
    }

    /// Complete durable delivery after live fan-out and every authority fence.
    /// A failed scrub can never reveal the staged row. Successful publication
    /// settles the turn here so later Drop cannot reinterpret its verdict.
    pub(crate) async fn publish_webchat(
        &self, sessions: &SessionManager, sid: &str, users: &duduclaw_auth::UserDb,
        generation: u64, policy: &crate::webchat::access::TargetPolicy, cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<(), ()> {
        let Some(rollback) = &self.rollback else { self.refuse_delivery(); return Err(()); };
        // A live-only fixed notice (no-responder, or one `persist_webchat`
        // found no session row for) has no session to fence.
        let live_only = rollback.delivery.no_responder_notice.load(std::sync::atomic::Ordering::SeqCst)
            || rollback.delivery.live_only_unstored.load(std::sync::atomic::Ordering::SeqCst);
        if live_only || rollback.delivery.failure_notice_only.load(std::sync::atomic::Ordering::SeqCst) {
            if !self.still_valid().await { return Err(()); }
            if !live_only {
                self.check_notice_incarnation(sessions, sid, &rollback.delivery).await?;
            }
            let allowed = users.with_acl_generation(generation, || policy.with_current(|| {
                !cancel.is_cancelled() && !self.revoked.load(std::sync::atomic::Ordering::SeqCst)
            }));
            if !matches!(allowed, Ok(Ok(true))) { self.refuse_delivery(); return Err(()); }
            rollback.delivery.published.store(true, std::sync::atomic::Ordering::SeqCst);
            rollback.delivery.publish(true);
            return Ok(());
        }
        let row = rollback.delivery.assistant_message.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        let Some((stored_sid, id)) = row else { self.refuse_delivery(); return Err(()); };
        if stored_sid != sid { self.refuse_delivery(); return Err(()); }
        if !self.still_valid().await { return Err(()); }
        let published = sessions.publish_webchat_message(sid, id, users, generation, policy,
            || !cancel.is_cancelled() && !self.revoked.load(std::sync::atomic::Ordering::SeqCst)).await;
        match published {
            Ok(true) => {
                rollback.delivery.published.store(true, std::sync::atomic::Ordering::SeqCst);
                rollback.delivery.publish(true);
                Ok(())
            }
            result => {
                // Fail closed either way; the WebChat turn then tells the
                // client with the fixed failure notice instead of a reply.
                match result {
                    Err(duduclaw_auth::AclDeliveryError::Contended) => warn!(session_id = sid,
                        "WebChat reply publication refused: delivery wait budget exhausted"),
                    Err(error) => warn!(session_id = sid, %error, "WebChat reply publication failed"),
                    Ok(_) => {}
                }
                self.refuse_delivery();
                Err(())
            }
        }
    }

    pub(super) async fn revoke_turn(&self) {
        use std::sync::atomic::Ordering;
        if self.revoked.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Some(rollback) = self.rollback.as_ref() {
            rollback
                .delivery
                .settle(&rollback.session_mgr, false)
                .await;
        }
    }

    /// Legacy callers have no place to retain a lease, so they receive a
    /// conservative refusal whenever this answer used protected source data.
    pub(super) fn into_legacy_parts(mut self) -> (String, Option<serde_json::Value>) {
        use std::sync::atomic::Ordering;
        if self.refused {
            self.revoked.store(true, Ordering::SeqCst);
            (CCR_DELIVERY_REFUSED_TEXT.to_string(), None)
        } else if self.guards.iter().any(|guard| !guard.is_empty()) {
            // Nothing source-derived reaches the caller, so the turn was not
            // delivered: latch it so `Drop` rolls the session row back too.
            self.revoked.store(true, Ordering::SeqCst);
            (CCR_LEASE_UNSUPPORTED_TEXT.to_string(), None)
        } else {
            (self.history_text.take().unwrap_or_else(|| std::mem::take(&mut self.text)), self.artifact.take())
        }
    }
}

impl Drop for GuardedReply {
    /// Last act of a guarded turn: publish the delivery verdict. Only a reply
    /// that actually carries a lease holds a rollback handle, so this is a
    /// no-op for every other reply.
    fn drop(&mut self) {
        let Some(rollback) = self.rollback.take() else {
            return;
        };
        let delivered = !std::thread::panicking()
            && !self.revoked.load(std::sync::atomic::Ordering::SeqCst);
        rollback.settle_on_drop(delivered);
    }
}

/// `true` when a guarded reply's source lease is gone. An unguarded caller
/// (`None`) is never "lost". Shared by every adapter so the rollback wiring
/// lives in one place instead of eleven.
pub async fn guard_lost(guarded: Option<&GuardedReply>) -> bool {
    match guarded {
        Some(reply) => !reply.still_valid().await,
        None => false,
    }
}


#[cfg(test)]
mod process_tests {
    use super::*;

    #[tokio::test]
    async fn process_json_widget_refusal_session_mismatch_and_unpublished_never_write() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("config.toml"), "[thinking]\npersist=true").unwrap();
        let sessions = Arc::new(SessionManager::new(&home.path().join("sessions.db")).unwrap());
        let sid = "webchat:process";
        sessions.get_or_create(sid, "worker").await.unwrap();
        sessions.append_message(sid, "assistant", "answer", 1).await.unwrap();
        let id = sessions.webchat_history(sid).await.unwrap()[0].id;
        let process = serde_json::json!({"version":1,"items":[{"kind":"step"}]});
        for case in ["widget", "refused", "mismatch", "unpublished", "disabled", "poisoned", "missing_manager", "invalid_redaction", "empty", "cleared", "ok"] {
            let delivery = Arc::new(CcrTurnDelivery::default());
            *delivery.assistant_message.lock().unwrap() = Some((if case == "mismatch" { "webchat:other" } else { sid }.into(), id));
            delivery.published.store(case != "unpublished", std::sync::atomic::Ordering::SeqCst);
            let reply = GuardedReply::new("answer".into(), None, Vec::new(),
                Some(TurnRollback { delivery, session_mgr: sessions.clone() })).await;
            if case == "refused" { reply.refuse_delivery(); }
            std::fs::write(home.path().join("config.toml"), format!("[thinking]\npersist={}", case != "disabled")).unwrap();
            crate::redaction_sources::set_current(home.path(), if case == "poisoned" {
                crate::redaction_sources::RedactionState::Poisoned
            } else { crate::redaction_sources::RedactionState::Disabled });
            if matches!(case, "poisoned" | "missing_manager" | "invalid_redaction") {
                let enabled = if case == "invalid_redaction" { "'invalid'" } else { "true" };
                std::fs::write(home.path().join("config.toml"),
                    format!("[thinking]\npersist=true\n[redaction]\nenabled={enabled}")).unwrap();
            }
            if case == "cleared" {
                sessions.acquire().await.execute("UPDATE sessions SET user_cleared_at='cleared' WHERE id=?1", [sid]).unwrap();
            }
            reply.persist_process(home.path(), &sessions, sid, case == "widget",
                if case == "empty" { None } else { Some(process.clone()) }).await;
            let saved: Option<String> = sessions.acquire().await.query_row(
                "SELECT process_json FROM session_messages WHERE id=?1", [id], |r| r.get(0)).unwrap();
            assert_eq!(saved.is_some(), case == "ok", "{case}");
            // Keep the test's manually staged row independent of Drop rollback.
            if let Some(rollback) = &reply.rollback {
                rollback.delivery.settled.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            sessions.acquire().await.execute("UPDATE sessions SET user_cleared_at=NULL WHERE id=?1", [sid]).unwrap();
        }
    }
}
