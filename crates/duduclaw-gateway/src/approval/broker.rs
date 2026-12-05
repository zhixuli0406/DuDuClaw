//! [`ApprovalBroker`] — the single HITL request/decide/await primitive.
//! Moved verbatim out of `approval.rs`.

use super::*;

impl ApprovalBroker {
    pub fn new(store: std::sync::Arc<ApprovalStore>) -> Self {
        Self { store }
    }

    #[cfg(test)]
    pub(crate) fn store_for_tests(&self) -> &ApprovalStore {
        &self.store
    }

    #[cfg(test)]
    pub(crate) fn connection_for_tests(&self) -> &Mutex<PrivateConnection> {
        &self.store.conn
    }

    /// Keep the connection and live-IO transaction boundary inside the broker.
    pub(crate) async fn with_live_write<T>(
        &self, write: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut conn = self.store.conn.lock().await;
        let tx = begin_live_write(&mut conn)?;
        let result = write(&tx)?;
        commit_live_write(tx)?;
        Ok(result)
    }

    pub(crate) async fn list_standing_send_grants(
        &self, owner: Option<&str>,
    ) -> Result<Vec<standing_send::Grant>, String> {
        let conn = self.store.conn.lock().await;
        if let Some(owner) = owner { return standing_send::store::list_for_owner(&conn, owner); }
        standing_send::store::list_all(&conn)
    }

    /// Open the on-disk store and wrap it in a broker.
    pub fn open(home_dir: &Path) -> Result<Self, String> {
        Ok(Self::new(std::sync::Arc::new(ApprovalStore::open(
            home_dir,
        )?)))
    }

    /// Read receipt ownership without exposing the writable approval store.
    pub(crate) async fn has_chat_admin_receipt(&self, id: &ApprovalId) -> Result<bool, String> {
        chat_admin::receipts::has_for_approval(&self.store, id).await
    }

    /// Look up a receipt by exact delivery coordinates; callers still verify its proof.
    pub(crate) async fn lookup_chat_admin_receipt(
        &self, channel: &str, account: &str, dm: &str, message_id: &str,
    ) -> Result<Option<chat_admin::receipts::Receipt>, String> {
        chat_admin::receipts::lookup_message(&self.store, channel, account, dm, message_id).await
    }

    /// Record a new pending approval. Restore-query arguments are represented
    /// by their structure and an exact ActionGrant digest, never replayable tokens. A non-positive `ttl` falls back to
    /// [`DEFAULT_TTL_SECONDS`] (a zero/negative TTL would mean "expire
    /// immediately", a fail-closed footgun for callers who forget it).
    pub async fn request(
        &self,
        agent_id: &str,
        action_kind: &str,
        summary: &str,
        payload: Value,
        ttl_seconds: i64,
    ) -> Result<ApprovalId, String> {
        let ttl = if ttl_seconds > 0 {
            ttl_seconds
        } else {
            DEFAULT_TTL_SECONDS
        };
        require_credential_free_payload(&payload)?;
        let stored_payload = approval_storage_payload(agent_id, &payload);
        let summary = if payload.get("name").and_then(Value::as_str)
            .is_some_and(|tool| duduclaw_redaction::egress::USER_SUPPLIED_RESTORE_TOOLS.contains(&tool))
        {
            format!("{}\n{}", payload["name"].as_str().unwrap_or("query"),
                stored_payload["action_grant"]["args_summary"])
        } else {
            duduclaw_redaction::token::mask_tokens_for_display(summary)
        };
        let rec = ApprovalRecord {
            id: ApprovalId::new(),
            agent_id: agent_id.to_string(),
            action_kind: action_kind.to_string(),
            summary: duduclaw_security::credential_detect::mask(&summary),
            payload: stored_payload,
            status: ApprovalStatus::Pending,
            created_at: Utc::now().to_rfc3339(),
            decided_at: None,
            decided_by: None,
            ttl_seconds: ttl,
            notify_channel: None,
            notify_chat_id: None,
            reminded_at: None,
            simulation: None,
            request_kind: RequestKind::Approval,
            binding: None,
            answer: None,
            invalidated_reason: None,
            on_behalf_of: raising_principal(),
            execution_result: None,
        };
        let id = rec.id.clone();
        self.store.insert(&rec).await?;
        info!(
            approval_id = %id,
            agent_id,
            action_kind,
            ttl_seconds = ttl,
            "approval requested"
        );
        // WP20: a pending approval nobody can see is a guaranteed TTL denial.
        // Push it to the humans who can decide it, on the channel they are
        // actually on. Best-effort and time-boxed — a channel outage must never
        // stop the approval from being filed.
        // Scheduling hint only. The gateway verifies the quarantined artifact
        // before either approving this SAME row or pushing its manual card.
        if !(action_kind == crate::expert_skills::SKILLS_ACTION_KIND
            && rec.payload.get("auto_approval_candidate").and_then(Value::as_bool) == Some(true))
        {
            self.push_new_request(&rec).await;
        }
        Ok(id)
    }

    /// Same as [`Self::request`], but additionally stamps a D1 **simulation
    /// narrative** (WebDreamer arXiv:2411.06559) on the row — the ActionGuard
    /// judge's structured "what will the world look like after this call
    /// runs" output. Deliberately a separate method rather than a new
    /// parameter on [`Self::request`]: `request` has ~20 existing call sites
    /// across the codebase and none of them need to change to pick this up.
    /// `simulation` should be built via [`SimulationNarrative::to_json`]; a
    /// `Value::Null` (or any value [`SimulationNarrative::from_json`] reads as
    /// empty) is stored as `None` so a caller that has nothing to say behaves
    /// exactly like [`Self::request`].
    pub async fn request_with_simulation(
        &self,
        agent_id: &str,
        action_kind: &str,
        summary: &str,
        payload: Value,
        ttl_seconds: i64,
        simulation: Value,
    ) -> Result<ApprovalId, String> {
        let ttl = if ttl_seconds > 0 {
            ttl_seconds
        } else {
            DEFAULT_TTL_SECONDS
        };
        let simulation = SimulationNarrative::from_json(&simulation);
        require_credential_free_payload(&payload)?;
        let stored_payload = approval_storage_payload(agent_id, &payload);
        let summary = if payload.get("name").and_then(Value::as_str)
            .is_some_and(|tool| duduclaw_redaction::egress::USER_SUPPLIED_RESTORE_TOOLS.contains(&tool))
        {
            format!("{}\n{}", payload["name"].as_str().unwrap_or("query"),
                stored_payload["action_grant"]["args_summary"])
        } else {
            duduclaw_redaction::token::mask_tokens_for_display(summary)
        };
        let rec = ApprovalRecord {
            id: ApprovalId::new(),
            agent_id: agent_id.to_string(),
            action_kind: action_kind.to_string(),
            summary: duduclaw_security::credential_detect::mask(&summary),
            payload: stored_payload,
            status: ApprovalStatus::Pending,
            created_at: Utc::now().to_rfc3339(),
            decided_at: None,
            decided_by: None,
            ttl_seconds: ttl,
            notify_channel: None,
            notify_chat_id: None,
            reminded_at: None,
            request_kind: RequestKind::Approval,
            binding: None,
            answer: None,
            invalidated_reason: None,
            simulation: if simulation.is_empty() {
                None
            } else {
                Some(simulation.to_json())
            },
            on_behalf_of: raising_principal(),
            execution_result: None,
        };
        let id = rec.id.clone();
        self.store.insert(&rec).await?;
        info!(
            approval_id = %id,
            agent_id,
            action_kind,
            ttl_seconds = ttl,
            "approval requested (with simulation narrative)"
        );
        self.push_new_request(&rec).await;
        Ok(id)
    }

    /// The DuDuClaw home directory backing this broker, or `None` for an
    /// in-memory (test) store. Channel notification needs it to read the
    /// encrypted channel config, the agent registry, and `users.db`; deriving
    /// it from `approvals.db`'s parent keeps [`ApprovalBroker::request`]'s
    /// signature untouched (every existing caller keeps working) while making
    /// the notification automatically OFF under `open_in_memory` — so no unit
    /// test ever attempts a network send.
    /// Record lifecycle receipts for a tool approval. No arguments or body text.
    pub fn record_tool_pending_state(&self, agent: &str, tool: &str, id: &ApprovalId, state: &str) {
        if !matches!(state, "pending" | "completed" | "cancelled") { return; }
        if let Some(home) = self.home_dir() {
            duduclaw_security::audit::append_tool_call_with_extras(
                &home, agent, "approval_request", "tool approval", true,
                &[("approval_id", serde_json::json!(id.as_str())), ("state", serde_json::json!(state)), ("pending_tool", serde_json::json!(tool))],
            );
        }
    }

    pub(crate) fn home_dir(&self) -> Option<PathBuf> {
        self.store
            .db_path
            .as_ref()
            .and_then(|p| duduclaw_core::private_sqlite::database_home(p).map(Path::to_path_buf))
    }

    /// WP20: push the freshly-filed approval to a channel and record where it
    /// landed. Silent no-op for in-memory stores and for kinds that own their
    /// own notification ([`SELF_NOTIFYING_KINDS`]).
    pub(crate) async fn push_new_request(&self, rec: &ApprovalRecord) {
        #[cfg(test)]
        if let Some(delivered) = crate::skill_trust::tests::capture_card(self.home_dir().as_deref(), rec) {
            if delivered { self.store.set_notify_target(&rec.id, "test", "admin").await.unwrap(); }
            return;
        }
        if duduclaw_mcp_boundary::io_authority::verify_before_io().is_err() { return; }
        if SELF_NOTIFYING_KINDS.contains(&rec.action_kind.as_str()) {
            return;
        }
        let Some(home) = self.home_dir() else { return };
        let fut = crate::approval_notify::notify_new_approval(&home, rec);
        match tokio::time::timeout(NOTIFY_TIMEOUT, fut).await {
            Ok(Some((channel, chat_id))) => {
                if let Err(e) = self
                    .store
                    .set_notify_target(&rec.id, &channel, &chat_id)
                    .await
                {
                    warn!(approval_id = %rec.id, error = %e, "approval push: target write failed");
                }
            }
            Ok(None) => {
                warn!(
                    approval_id = %rec.id,
                    action_kind = %rec.action_kind,
                    "approval push: no reachable channel destination — this approval \
                     is only visible in the dashboard and WILL auto-deny at TTL"
                );
            }
            Err(_) => warn!(approval_id = %rec.id, "approval push timed out"),
        }
    }

    /// WP20: send the "about to auto-deny" nudge exactly once, if due. Called
    /// from the paths that already read a pending row, so no new loop exists.
    pub(super) async fn maybe_remind(&self, rec: &ApprovalRecord, now: DateTime<Utc>) {
        if !rec.reminder_due(now) {
            return;
        }
        // F5-C (review F4-L7): a bound request is answered only in the exact
        // account, conversation and person it is bound to, by full id. The
        // legacy reminder would push a button card with an employee's bot
        // token to `notify_chat_id`, so bound rows are never reminded here.
        if rec.binding.is_some() {
            return;
        }
        // P2-A M-3: kinds whose pushes are capped elsewhere get no reminder —
        // a reminder would bypass that cap (and, for a responsibility
        // question, carry the employee's text with buttons).
        if super::no_reminder(&rec.action_kind) {
            return;
        }
        let Some(home) = self.home_dir() else { return };
        // Claim first, send second: losing the race means someone else is
        // sending, and a claim that is never followed by a successful send is
        // strictly better than a reminder storm.
        match self.store.claim_reminder(&rec.id, &now.to_rfc3339()).await {
            Ok(true) => {
                if duduclaw_mcp_boundary::io_authority::verify_before_io().is_err() { return; }
                // B5: an admin who already has the dashboard open in a
                // browser tab gets routed straight to the inbox row at the
                // exact instant the channel nudge fires below — no reason
                // to make them separately notice a channel ping when the tab
                // is already open. Independent of the channel push outcome:
                // same-origin dashboard navigation is free and does not need
                // a reachable channel destination (unlike `notify_reminder`,
                // which may find none — see `push_new_request`'s
                // "dashboard-only" warning case).
                crate::dashboard_navigate::push_dashboard_navigate(&reminder_navigate_path(
                    &rec.id,
                ));

                let fut = crate::approval_notify::notify_reminder(&home, rec);
                match tokio::time::timeout(NOTIFY_TIMEOUT, fut).await {
                    // The reminder is also the retry: when the FIRST push found
                    // no destination (or failed), `notify_reminder` re-resolves
                    // the chain and may land somewhere new. That destination
                    // must be written back — `notify_chat_id` is what the
                    // inbound button handler matches the presser against, so
                    // without this the reminder would carry buttons that can
                    // never authorize anyone (dead buttons, the exact
                    // silent-failure class WP20 exists to remove).
                    Ok(Some((channel, chat_id))) => {
                        if notify_target_changed(rec, &channel, &chat_id) {
                            if let Err(e) = self
                                .store
                                .set_notify_target(&rec.id, &channel, &chat_id)
                                .await
                            {
                                warn!(approval_id = %rec.id, error = %e,
                                      "approval reminder: target write-back failed");
                            }
                        }
                    }
                    Ok(None) => warn!(
                        approval_id = %rec.id,
                        "approval reminder: still no reachable destination"
                    ),
                    Err(_) => warn!(approval_id = %rec.id, "approval reminder timed out"),
                }
            }
            Ok(false) => {}
            Err(e) => warn!(approval_id = %rec.id, error = %e, "approval reminder claim failed"),
        }
    }

    /// Fetch the full record (payload included) for re-dispatch.
    pub async fn get(&self, id: &ApprovalId) -> Result<Option<ApprovalRecord>, String> {
        self.store.get(id).await
    }

    /// Current status. Opportunistically expires the record first so a
    /// caller polling past the TTL observes `Expired` without needing a
    /// separate sweep.
    pub async fn poll(&self, id: &ApprovalId) -> Result<ApprovalStatus, String> {
        let rec = self
            .store
            .get(id)
            .await?
            .ok_or_else(|| format!("approval {id} not found"))?;
        let now = Utc::now();
        if rec.is_stale(now) {
            // Best-effort expire; ignore race (someone may have just decided).
            let _ = self
                .store
                .decide_if_pending(
                    id,
                    ApprovalStatus::Expired,
                    DECIDED_BY_TTL,
                    &now.to_rfc3339(),
                )
                .await?;
            // Re-read to report the authoritative post-expiry status.
            let fresh = self.store.get(id).await?;
            return Ok(fresh.map(|r| r.status).unwrap_or(ApprovalStatus::Expired));
        }
        // WP20: `await_decision` drives this every couple of seconds while a
        // caller blocks, so the ⅔-TTL nudge rides along for free.
        self.maybe_remind(&rec, now).await;
        Ok(rec.status)
    }

    /// Approve or deny a pending approval. Idempotent-safe: refuses to
    /// change a terminal state (a second decide — including double-approve
    /// — is rejected). The store's `WHERE status = 'pending'` guard closes
    /// the concurrent-decider race.
    pub async fn decide(
        &self,
        id: &ApprovalId,
        approve: bool,
        decided_by: &str,
    ) -> Result<(), String> {
        self.decide_unbound(id, approve, decided_by, false).await
    }

    /// Gateway-only policy decision; no additional approval row or grant.
    pub(crate) async fn decide_by_skill_trust_policy(
        &self, id: &ApprovalId, decided_by: &str,
    ) -> Result<(), String> {
        let rec = self.store.get(id).await?.ok_or("找不到技能核准單")?;
        if rec.status != ApprovalStatus::Pending
            || rec.action_kind != crate::expert_skills::SKILLS_ACTION_KIND
            || !decided_by.starts_with("policy:skill_trust:")
        {
            return Err("這張核准單不能依自家技能來源設定核准".into());
        }
        // Keep the existing binding, expiry, lease and pending CAS checks.
        self.decide_unbound(id, true, decided_by, false).await
    }

    /// Outbound authority is re-read inside the decision path, never supplied as a boolean.
    pub async fn decide_egress_dashboard(
        &self, id: &ApprovalId, ctx: &duduclaw_auth::UserContext, approve: bool,
    ) -> Result<(), String> {
        self.decide_unbound_inner(id, approve, &format!("dashboard:{}", ctx.user_id), false, None, Some(ctx)).await
    }

    /// Persist a decision from caller-verified identity. The future decision
    /// service MUST verify a live Active Admin and matching chat proof before
    /// using ChatAdmin, including for egress_guard records. This method does
    /// not establish identity from the approval payload or tool arguments.
    /// Dashboard outbound decisions use decide_egress_dashboard, which
    /// re-loads the signed-in user's current department review authority.
    pub(crate) async fn decide_as(
        &self,
        id: &ApprovalId,
        approve: bool,
        by: &chat_admin::DecisionActor,
    ) -> Result<(), String> {
        match by {
            chat_admin::DecisionActor::Dashboard { user_id } => {
                self.decide_unbound(id, approve, &format!("dashboard:{user_id}"), false).await
            }
            chat_admin::DecisionActor::ChatAdmin(entry) => {
                self.decide_unbound_inner(
                    id, approve, &entry.decided_by().to_string(), true, Some(entry), None,
                ).await
            }
        }
    }

    async fn decide_unbound(&self, id: &ApprovalId, approve: bool, decided_by: &str, egress_admin: bool) -> Result<(), String> {
        self.decide_unbound_inner(id, approve, decided_by, egress_admin, None, None).await
    }

    async fn decide_unbound_inner(
        &self, id: &ApprovalId, approve: bool, decided_by: &str, egress_admin: bool,
        ledger: Option<&chat_admin::LedgerEntry>,
        dashboard: Option<&duduclaw_auth::UserContext>,
    ) -> Result<(), String> {
        let rec = self
            .store
            .get(id)
            .await?
            .ok_or_else(|| format!("approval {id} not found"))?;
        if rec.action_kind == "db_source_grant" {
            let ctx = dashboard.ok_or("database grants require an authenticated dashboard Admin")?;
            self.require_current_dashboard_role(ctx, duduclaw_auth::UserRole::Admin)?;
        }
        if !super::is_outbound_data_card(&rec) && let Some(ctx) = dashboard {
            // Preserve the old Admin gate for callers using this entry for
            // non-outbound cards (notably database source grants).
            self.require_current_dashboard_role(ctx, duduclaw_auth::UserRole::Admin)?;
        }
        if super::is_outbound_data_card(&rec) && dashboard.is_none() && (!egress_admin || ledger.is_none()) {
            return Err(super::outbound::REFUSAL.into());
        }
        if rec.binding.is_some() || rec.request_kind != RequestKind::Approval {
            return Err("bound requests require authenticated decision context".into());
        }
        if rec.is_stale(Utc::now()) {
            self.store
                .decide_if_pending(
                    id,
                    ApprovalStatus::Expired,
                    DECIDED_BY_TTL,
                    &Utc::now().to_rfc3339(),
                )
                .await?;
            return Err("approval expired".into());
        }
        if rec.status.is_terminal() {
            return Err(format!(
                "approval {id} already {} — refusing to change terminal state",
                rec.status.as_str()
            ));
        }
        let new_status = if approve {
            ApprovalStatus::Approved
        } else {
            ApprovalStatus::Denied
        };
        let decided_at = Utc::now().to_rfc3339();
        // Re-load immediately before the store CAS. A prior list/preflight is
        // never authority, and generic dashboard decided_by strings grant nothing.
        let reviewer = if super::is_outbound_data_card(&rec) {
            match dashboard {
                Some(ctx) => Some(self.require_outbound_reviewer(ctx, &rec)?),
                None => None,
            }
        } else { None };
        let n = match ledger {
            Some(entry) => self.store.decide_if_pending_with_ledger(id, approve, entry, &decided_at).await?,
            None => self.store.decide_if_pending(id, new_status, decided_by, &decided_at).await?,
        };
        if n == 0 {
            // Lost the race to another decider between get() and update.
            return Err(format!("approval {id} was decided concurrently"));
        }
        if super::is_outbound_data_card(&rec) && let Some(home) = self.home_dir() {
            if let Some(ctx) = reviewer {
                super::outbound::audit(&home, &rec, &ctx.user_id, ctx.is_admin(), Some(approve));
            } else if let Some(entry) = ledger {
                super::outbound::audit(&home, &rec, &entry.user_id.to_string(), true, Some(approve));
            }
        }
        info!(approval_id = %id, decision = new_status.as_str(), decided_by, "approval decided");
        Ok(())
    }

    /// RM-027: take a short exclusive decision lease (`secs`, at least 1).
    /// One atomic UPDATE: `Ok(None)` when the approval is not pending, is
    /// already past its TTL, or someone else holds a live lease. Callers that
    /// apply a side effect re-check with [`Self::renew_decision_lease`] after
    /// any wait and record the outcome with [`Self::decide_with_lease`].
    pub async fn take_decision_lease(&self, id: &ApprovalId, secs: i64) -> Result<Option<DecisionLease>, String> {
        let token = ApprovalId::new().as_str().to_string();
        let now = Utc::now();
        let until = now + chrono::Duration::seconds(secs.max(1));
        let taken = self
            .store
            .take_lease(id, &token, &now.to_rfc3339(), &until.to_rfc3339())
            .await?;
        Ok(taken.then_some(DecisionLease { token }))
    }

    /// Re-confirm and extend a held lease: `false` once it lapsed, the row
    /// left `pending`, or the approval's TTL passed (the caller must then not
    /// apply anything).
    pub async fn renew_decision_lease(&self, id: &ApprovalId, lease: &DecisionLease, secs: i64) -> Result<bool, String> {
        let now = Utc::now();
        let until = now + chrono::Duration::seconds(secs.max(1));
        self.store
            .renew_lease(id, &lease.token, &now.to_rfc3339(), &until.to_rfc3339())
            .await
    }

    /// RM-027 round 4: extend a held lease **without** re-judging the TTL
    /// (`false` once it lapsed or the row left `pending`). Only for a holder
    /// that already passed its final in-TTL check right before committing
    /// its side effect — see [`LeaseKeeper::mark_committed`].
    pub async fn extend_decision_lease(&self, id: &ApprovalId, lease: &DecisionLease, secs: i64) -> Result<bool, String> {
        let now = Utc::now();
        let until = now + chrono::Duration::seconds(secs.max(1));
        self.store
            .extend_lease(id, &lease.token, &now.to_rfc3339(), &until.to_rfc3339())
            .await
    }

    /// RM-027 round 4: keep `lease` (taken for `secs`) alive in the
    /// background until the returned [`LeaseKeeper`] is dropped. Renews
    /// every quarter of `secs` (at least every 250 ms): through
    /// [`Self::renew_decision_lease`] (inside the TTL) until
    /// [`LeaseKeeper::mark_committed`], through
    /// [`Self::extend_decision_lease`] afterwards. A refused renewal marks
    /// the keeper [`LeaseKeeper::lost`] and stops it; a transient store
    /// error is retried on the next tick.
    ///
    /// RM-027 round 5: `committed_max` caps the lease's life after
    /// [`LeaseKeeper::mark_committed`]. No extension reaches past
    /// `mark_committed + committed_max` (each one is shortened to what is
    /// left), and once it is spent the keeper stops, marks itself
    /// [`LeaseKeeper::expired`] and lets the lease lapse (it ends within
    /// about a second of the cap). From then on the row is free again: the
    /// TTL sweep can expire it, and the side effect's journal recovery takes
    /// a lease of its own to record the outcome.
    pub fn keep_decision_lease(
        &self,
        id: &ApprovalId,
        lease: &DecisionLease,
        secs: i64,
        committed_max: Duration,
    ) -> LeaseKeeper {
        use std::sync::atomic::{AtomicBool, Ordering};
        let committed = std::sync::Arc::new(std::sync::OnceLock::<std::time::Instant>::new());
        let lost = std::sync::Arc::new(AtomicBool::new(false));
        let expired = std::sync::Arc::new(AtomicBool::new(false));
        let broker = self.clone();
        let id = id.clone();
        let lease = DecisionLease { token: lease.token.clone() };
        let secs = secs.max(1);
        let interval = Duration::from_millis(((secs as u64) * 1000 / 4).max(250));
        let (c, l, x) = (committed.clone(), lost.clone(), expired.clone());
        // Seconds an extension may still grant: `None` = the committed
        // lifetime is spent (stop extending).
        let extension = move |since: std::time::Instant| -> Option<i64> {
            let left = committed_max.saturating_sub(since.elapsed());
            if left.is_zero() {
                return None;
            }
            Some((left.as_secs_f64().ceil() as i64).clamp(1, secs))
        };
        let task = tokio::spawn(async move {
            loop {
                tokio::time::sleep(interval).await;
                let renewed = match c.get().copied() {
                    Some(since) => match extension(since) {
                        Some(grant) => broker.extend_decision_lease(&id, &lease, grant).await,
                        None => {
                            x.store(true, Ordering::SeqCst);
                            warn!(
                                approval_id = %id,
                                max_secs = committed_max.as_secs(),
                                "committed decision lease reached its maximum lifetime — \
                                 letting it lapse (the journal recovery completes the decision)"
                            );
                            break;
                        }
                    },
                    None => match broker.renew_decision_lease(&id, &lease, secs).await {
                        // The holder marked the commit while this in-TTL
                        // renewal was in flight: retry as an extension.
                        Ok(false) if c.get().is_some() => match c.get().copied().and_then(extension) {
                            Some(grant) => broker.extend_decision_lease(&id, &lease, grant).await,
                            None => {
                                x.store(true, Ordering::SeqCst);
                                Ok(false)
                            }
                        },
                        other => other,
                    },
                };
                match renewed {
                    Ok(true) => {}
                    Ok(false) => {
                        l.store(true, Ordering::SeqCst);
                        break;
                    }
                    Err(e) => warn!(approval_id = %id, error = %e, "decision lease renewal failed (retrying)"),
                }
            }
        });
        LeaseKeeper { committed, lost, expired, task }
    }

    /// Give a lease back without deciding (best-effort; it lapses anyway).
    pub async fn release_decision_lease(&self, id: &ApprovalId, lease: &DecisionLease) {
        if let Err(e) = self.store.release_lease(id, &lease.token).await {
            warn!(approval_id = %id, error = %e, "decision lease release failed (it lapses on its own)");
        }
    }

    /// Record the terminal decision under a live lease (clears the lease).
    /// Not refused for a TTL that passed while the lease held the row.
    pub async fn decide_with_lease(
        &self,
        id: &ApprovalId,
        lease: &DecisionLease,
        approve: bool,
        decided_by: &str,
    ) -> Result<(), String> {
        let status = if approve { ApprovalStatus::Approved } else { ApprovalStatus::Denied };
        let n = self
            .store
            .decide_leased(id, &lease.token, status, decided_by, &Utc::now().to_rfc3339())
            .await?;
        if n == 0 {
            return Err(format!("approval {id}: the decision lease lapsed or the row is no longer pending"));
        }
        info!(approval_id = %id, decision = status.as_str(), decided_by, "approval decided (leased)");
        Ok(())
    }

    /// Actor-aware equivalent of decide_as while an org-change decision
    /// lease owns the row. Preserve the lease/TTL contract and atomically
    /// consume the receipt with the ledger and decision; never release the
    /// lease just to use an ordinary unleased write.
    pub(crate) async fn decide_as_with_lease(
        &self, id: &ApprovalId, lease: &DecisionLease, approve: bool,
        actor: &chat_admin::DecisionActor,
    ) -> Result<(), String> {
        match actor {
            chat_admin::DecisionActor::Dashboard { user_id } =>
                self.decide_with_lease(id, lease, approve, &format!("dashboard:{user_id}")).await,
            chat_admin::DecisionActor::ChatAdmin(entry) => {
                let n = self.store.decide_leased_with_ledger(
                    id, &lease.token, approve, entry, &Utc::now().to_rfc3339(),
                ).await?;
                if n == 0 {
                    return Err(format!("approval {id}: the decision lease lapsed or the row is no longer pending"));
                }
                info!(approval_id = %id, decided_by = %entry.decided_by(), "approval decided (leased chat-admin)");
                Ok(())
            }
        }
    }

    /// Test-only seam: stamp the delivered notification destination without
    /// going through a real channel send, so `approval_notify`'s inbound tests
    /// can exercise the destination-match authorization path.
    #[cfg(test)]
    pub(crate) async fn set_notify_target_for_test(
        &self,
        id: &ApprovalId,
        channel: &str,
        chat_id: &str,
    ) -> Result<(), String> {
        self.store.set_notify_target(id, channel, chat_id).await
    }

    /// All pending approvals, optionally filtered to one agent. Sweeps
    /// stale rows first so the returned set never contains an expired
    /// pending row.
    pub async fn list_pending(
        &self,
        agent_id: Option<&str>,
    ) -> Result<Vec<ApprovalRecord>, String> {
        self.expire_stale().await?;
        self.store.list_pending(agent_id).await
    }

    pub(crate) async fn set_execution_result_once(&self, id: &ApprovalId, result: &Value) -> Result<bool, String> {
        let result = crate::admin_ai::card::execution_result_projection(result);
        self.store.set_execution_result_once(id, &result).await
    }

    pub(crate) async fn list_decided(
        &self, agent_id: Option<&str>, action_kind: Option<&str>, limit: u32,
    ) -> Result<Vec<ApprovalRecord>, String> {
        self.expire_stale().await?;
        self.store.list_decided(agent_id, action_kind, limit).await
    }

    /// Every approval of one `action_kind`, any status.
    pub async fn list_by_kind(&self, kind: &str) -> Result<Vec<ApprovalRecord>, String> {
        self.store.list_by_kind(kind).await
    }

    /// SR5 item 3: every card of `agent_id` still `pending` or `approved`
    /// (not yet consumed), any kind — what a tombstone must invalidate.
    pub async fn list_open_for_agent(&self, agent_id: &str) -> Result<Vec<ApprovalId>, String> {
        self.expire_stale().await?;
        self.store.list_open_ids_for_agent(agent_id).await
    }

    /// Withdraw a pending approval as a system DENY (`decided_by` names why).
    /// Returns `false` when it was no longer pending.
    pub async fn withdraw(&self, id: &ApprovalId, decided_by: &str) -> Result<bool, String> {
        let n = self
            .store
            .decide_if_pending(
                id,
                ApprovalStatus::Denied,
                decided_by,
                &Utc::now().to_rfc3339(),
            )
            .await?;
        if n > 0 && let Some(home) = self.home_dir() {
            match self.get(id).await {
                Ok(Some(rec)) => chat_admin::sync::spawn_expire(home, rec),
                _ => warn!("chat-admin withdrawn card snapshot unavailable"),
            }
        }
        Ok(n > 0)
    }

    /// Overwrite an approval's summary and payload (data-subject erase).
    pub async fn replace_text(
        &self,
        id: &ApprovalId,
        summary: &str,
        payload: &Value,
    ) -> Result<(), String> {
        self.store.replace_text(id, summary, payload).await?;
        if let Some(home) = self.home_dir() {
            chat_admin::sync::spawn_owner_sync(home, id.clone());
        }
        Ok(())
    }

    /// Sweep: mark every pending approval past its TTL as `expired`.
    /// Returns the number expired. TTL expiry counts as DENY.
    pub async fn expire_stale(&self) -> Result<u64, String> {
        if let Some(home) = self.home_dir() {
            let conn = self.store.conn.lock().await;
            if let Err(error) = standing_send::lifecycle::refresh(&conn, &home) {
                warn!(%error, "standing authorization sweep unavailable; standing sends remain fail closed");
            }
        }
        let now = Utc::now();
        let pending = self.store.list_pending(None).await?;
        let mut expired = 0u64;
        for rec in pending {
            if rec.is_stale(now) {
                let n = self
                    .store
                    .decide_if_pending(
                        &rec.id,
                        ApprovalStatus::Expired,
                        DECIDED_BY_TTL,
                        &now.to_rfc3339(),
                    )
                    .await?;
                expired += n as u64;
            } else if rec.reminder_due(now) && self.home_dir().is_some() && !super::no_reminder(&rec.action_kind) {
                // WP20: piggyback the ⅔-TTL reminder on the sweep that already
                // walks every pending row — covers approvals nobody is polling.
                //
                // Detached, unlike the `poll` path: `expire_stale` runs inside
                // the dashboard's `approvals.list` RPC, and awaiting N channel
                // sends there would make a UI call as slow as the slowest bot
                // API. The once-only DB claim inside `maybe_remind` still
                // guarantees a single send per approval.
                let broker = self.clone();
                let authority = duduclaw_mcp_boundary::io_authority::capture();
                tokio::spawn(async move { authority.scope(broker.maybe_remind(&rec, now)).await });
            }
        }
        if expired > 0 {
            info!(
                count = expired,
                "approvals expired by TTL (treated as deny)"
            );
        }
        Ok(expired)
    }

    /// Block until the approval reaches a terminal state or its TTL
    /// elapses, polling every `poll_interval`. Returns `Expired` on TTL —
    /// which callers MUST treat as a denial (fail-closed). Max wait is
    /// bounded by the record's own TTL.
    pub async fn await_decision(
        &self,
        id: &ApprovalId,
        poll_interval: Duration,
    ) -> Result<ApprovalStatus, String> {
        // Bound the loop by the record's TTL so we can never wait forever.
        let deadline = {
            let rec = self
                .store
                .get(id)
                .await?
                .ok_or_else(|| format!("approval {id} not found"))?;
            rec.expires_at()
        };
        loop {
            let status = self.poll(id).await?;
            if status.is_terminal() {
                return Ok(status);
            }
            // Past deadline but poll() hasn't expired it yet (clock skew /
            // unparseable ts already handled inside poll) — force expire.
            if let Some(exp) = deadline {
                if Utc::now() >= exp {
                    let n = self
                        .store
                        .decide_if_pending(
                            id,
                            ApprovalStatus::Expired,
                            DECIDED_BY_TTL,
                            &Utc::now().to_rfc3339(),
                        )
                        .await?;
                    if n > 0 {
                        return Ok(ApprovalStatus::Expired);
                    }
                    // RM-027 round 4: the expiry did not land — a decider
                    // got there first, or a live decision lease keeps the
                    // row (its holder is committing and will record the
                    // outcome). Report the authoritative status, never a
                    // guessed `Expired`; still pending ⇒ keep waiting for the
                    // lease holder (or for its lease to lapse, after which
                    // the expiry above lands).
                    let status = self
                        .store
                        .get(id)
                        .await?
                        .map(|r| r.status)
                        .unwrap_or(ApprovalStatus::Expired);
                    if status.is_terminal() {
                        return Ok(status);
                    }
                }
            }
            tokio::time::sleep(poll_interval).await;
        }
    }
}

impl LeaseKeeper {
    /// The holder passed its final in-TTL check and is committing: from now
    /// on renew without re-judging the TTL — for at most the keeper's
    /// `committed_max` (counted from the first call; later calls are no-ops).
    pub fn mark_committed(&self) {
        let _ = self.committed.set(std::time::Instant::now());
    }

    /// The committed lifetime ran out: the keeper stopped extending and the
    /// lease lapses (RM-027 round 5). The holder's own decision write may
    /// then fail; the journal recovery completes it under a new lease.
    pub fn expired(&self) -> bool {
        self.expired.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// A renewal was refused (the lease lapsed, the row was decided, or —
    /// before [`Self::mark_committed`] — the TTL passed). Nothing may be
    /// committed under the lease any more.
    pub fn lost(&self) -> bool {
        self.lost.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Drop for LeaseKeeper {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// B5: the dashboard route a "⅔-TTL about to auto-deny" push routes an open
/// tab to — the exact `/inbox?item=<id>` H5 deep-link contract `InboxPage`
/// already reads (see `deep_link.rs`'s `DeepLinkKind::Approval` for the
/// external-URL twin of this same route, used by the channel-side push).
pub(super) fn reminder_navigate_path(id: &ApprovalId) -> String {
    format!("/inbox?item={}", id.as_str())
}

// ── Decision source: agent.toml [capabilities] ──────────────
