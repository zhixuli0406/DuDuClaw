//! v1.82 fail-closed approval gate — the engine side. See
//! [`crate::autopilot_approval`] for the full lifecycle and the defect it
//! closes. Everything here fails closed: no path performs a gated action
//! except [`AutopilotEngine::execute_approved`], after the frozen payload was
//! verified against the ledger, the ledger row claimed, and — under the rule
//! fence that rule writes wait on — the rule found unchanged and enabled, its
//! breaker closed, the autonomy setting allowing it, the decision inside the
//! execution window, and the approval consumed.

use super::*;

use crate::approval::{ApprovalBroker, ApprovalId, ApprovalRecord, ApprovalStatus};
use crate::autopilot_approval::{
    self as gate, FrozenDispatch, NoticePush, RESULT_APPROVAL_ERROR, RESULT_AWAITING,
    RESULT_BLOCKED, RESULT_BREAKER_OPEN, RESULT_DENIED, RESULT_EXPIRED, RESULT_FAILURE,
    RESULT_SKIPPED, RESULT_STALE, RESULT_SUCCESS, RESULT_UNCERTAIN,
};
use crate::autopilot_store::{
    AutopilotDispatchRow, DISPATCH_AWAITING, DISPATCH_EXECUTING, DISPATCH_REQUESTING,
    DISPATCH_SETTLED, PUSH_GAVE_UP, PUSH_NO_TARGET, PUSH_PENDING, PUSH_QUEUED, PUSH_SENT,
    PUSH_SUPPRESSED, StepApprovalBindMode,
};

/// Test replacement of the outcome chat push: `(rule_id, body) -> result`.
#[cfg(test)]
pub(super) type TestPusher = Arc<dyn Fn(&str, &str) -> NoticePush + Send + Sync>;

impl AutopilotEngine {
    // ── Startup ─────────────────────────────────────────────

    /// Loud startup report of the gate's wiring, plus a warning for every
    /// stored rule whose `require_approval` is not a JSON boolean (such a
    /// rule is treated as requiring approval).
    pub(super) async fn log_approval_gate_wiring(&self) {
        let rules = match self.store.list_rules().await {
            Ok(rules) => rules,
            Err(e) => {
                warn!(error = %e, "autopilot: could not list rules for the approval-gate startup check");
                Vec::new()
            }
        };
        let mut gated = 0usize;
        for rule in &rules {
            let action: Value = serde_json::from_str(&rule.action).unwrap_or(Value::Null);
            if let Some(odd) = crate::approval::require_approval_malformed(&action) {
                warn!(
                    rule = %rule.name,
                    rule_id = %rule.id,
                    value = %duduclaw_core::truncate_chars(&odd.to_string(), 40),
                    "autopilot: stored rule has a non-boolean require_approval — treating it as true \
                     (fail closed); fix the rule to true or false"
                );
            }
            if crate::approval::rule_requires_approval(&action) {
                gated += 1;
            }
        }
        if self.approval_broker.is_some() {
            info!(gated_rules = gated, "autopilot: approval gate attached — gated rules wait for an Admin's approval");
        } else {
            error!(
                gated_rules = gated,
                "autopilot: NO approval service attached — every rule with require_approval is \
                 BLOCKED (fail closed) and will not run until the gateway attaches the ApprovalBroker"
            );
        }
    }

    // ── Trigger ─────────────────────────────────────────────

    /// A matched, breaker-allowed (and screened) rule that requires approval.
    /// Files one approval freezing the rendered action, or blocks. Never
    /// performs the action.
    pub(super) async fn gate_on_approval(
        &self,
        origin: EventOrigin,
        rule: &AutopilotRuleRow,
        event_name: &str,
        action: &Value,
        fields: &serde_json::Map<String, Value>,
        screen_note: Option<String>,
    ) {
        if !self.admit_department_rule(origin, rule, fields, chrono::Utc::now()).await { return; }
        let note = |base: String| match &screen_note {
            Some(n) => format!("{n}｜{base}"),
            None => base,
        };
        if let Some(odd) = crate::approval::require_approval_malformed(action) {
            warn!(
                rule_id = %rule.id,
                value = %duduclaw_core::truncate_chars(&odd.to_string(), 40),
                "autopilot: require_approval is not a boolean — treating it as true (fail closed)"
            );
        }
        // Same re-check `execute_action` makes after an awaited screening.
        if let Err(reason) = self.autonomy_check(action, fields) {
            self.record_fire(rule, RESULT_SKIPPED, note(reason)).await;
            return;
        }
        let Some(broker) = self.approval_broker.clone() else {
            error!(
                rule = %rule.name,
                rule_id = %rule.id,
                "autopilot: rule requires approval but no approval service is attached — action BLOCKED"
            );
            let detail = format!("需要核准，但核准服務沒有接上；動作沒有執行（{event_name}）");
            self.record_fire(rule, RESULT_BLOCKED, note(detail.clone())).await;
            self.approval_notice(&rule.id, &rule.name, RESULT_BLOCKED, &detail).await;
            return;
        };

        // Render exactly what would run, from the perception-neutralized
        // copy (P2-5), so the card never resurrects a raw injection payload.
        let perception = sanitize_perception_fields(fields, &self.home_dir);
        let eff_fields: &serde_json::Map<String, Value> = match &perception {
            Some((m, _)) => m,
            None => fields,
        };
        let banner = perception.as_ref().and_then(|(_, b)| b.as_deref());
        let frozen = match self
            .prepare_action(&rule.id, &rule.name, action, fields, eff_fields, banner)
            .await
        {
            Ok(Some(frozen)) => frozen,
            Ok(None) => {
                // ProactiveGate said "do not interrupt": nothing to approve.
                self.record_fire(
                    rule,
                    RESULT_SUCCESS,
                    note(format!("Triggered by {event_name}（AI 判斷不需要通知，未送審）")),
                )
                .await;
                return;
            }
            Err(e) => {
                self.record_fire(rule, RESULT_FAILURE, note(e)).await;
                return;
            }
        };

        let rule_hash = gate::rule_revision_hash(rule);
        let dispatch = FrozenDispatch {
            dispatch_id: uuid::Uuid::new_v4().to_string(),
            rule_id: rule.id.clone(),
            rule_name: rule.name.clone(),
            rule_hash: rule_hash.clone(),
            event: event_name.to_string(),
            event_ref: gate::event_ref(event_name, fields),
            source_agent: fields.get("agent_id").and_then(Value::as_str).map(str::to_string),
            action: frozen,
        };
        let now_utc = chrono::Utc::now();
        let ttl = crate::approval::DEFAULT_TTL_SECONDS;
        let latest = gate::latest_execution_at(now_utc, ttl);
        let payload = dispatch.approval_payload(&latest);
        if let Some(detail) = approval_payload_refusal(&payload) {
            self.record_fire(rule, RESULT_APPROVAL_ERROR, note(detail.clone())).await;
            self.approval_notice(&rule.id, &rule.name, RESULT_APPROVAL_ERROR, &detail).await;
            return;
        }
        let now = now_utc.to_rfc3339();
        let dedupe = gate::dedupe_key(&rule.id, &rule_hash, event_name, fields);
        let ledger = dispatch.ledger_row(&now, &dedupe);
        match self.store.insert_dispatch(&ledger).await {
            Ok(true) => {}
            Ok(false) => {
                // M1: the same ingress event already filed a card for this
                // rule revision (e.g. read by a second gateway process).
                info!(
                    rule_id = %rule.id,
                    event = event_name,
                    "autopilot: duplicate ingress event for an approval-gated rule — no second card"
                );
                self.record_fire(
                    rule,
                    RESULT_SKIPPED,
                    note(format!("同一個事件已經為這條規則送審過，不重複送審（{event_name}）")),
                )
                .await;
                return;
            }
            Err(e) => {
                let detail = format!("無法寫入核准紀錄：{e}");
                self.record_fire(rule, RESULT_APPROVAL_ERROR, note(detail.clone())).await;
                self.approval_notice(&rule.id, &rule.name, RESULT_APPROVAL_ERROR, &detail).await;
                return;
            }
        }
        let filed = broker
            .request(gate::REQUESTER, gate::ACTION_KIND, &dispatch.summary(&latest), payload, ttl)
            .await;
        let approval_id = match filed {
            Ok(id) => id,
            Err(e) => {
                let detail = format!("無法建立核准單：{e}");
                self.settle_fire(rule, &ledger, note(detail)).await;
                return;
            }
        };
        match self
            .store
            .mark_dispatch_awaiting(&dispatch.dispatch_id, approval_id.as_str())
            .await
        {
            Ok(true) => {}
            other => {
                // The ledger cannot track this card: withdraw it so it can
                // never be approved into an untracked execution.
                let _ = broker.withdraw(&approval_id, "system:autopilot_ledger_error").await;
                let detail = match other {
                    Err(e) => format!("核准單已撤回：無法更新核准紀錄（{e}）"),
                    _ => "核准單已撤回：核准紀錄已被其他流程處理".to_string(),
                };
                self.settle_fire(rule, &ledger, note(detail)).await;
                return;
            }
        }
        info!(
            approval_id = %approval_id,
            dispatch_id = %dispatch.dispatch_id,
            rule = %rule.name,
            rule_id = %rule.id,
            "autopilot: action gated on human approval — nothing runs until an Admin approves"
        );
        self.record_fire(
            rule,
            RESULT_AWAITING,
            note(format!(
                "等待管理員核准（核准單 {}，{event_name}）",
                duduclaw_core::truncate_chars(approval_id.as_str(), 8)
            )),
        )
        .await;
        self.activity(
            "autopilot_awaiting_approval",
            format!("自動化規則「{}」在 {event_name} 觸發，等待管理員核准", rule.name),
            json_meta(&rule.id, &dispatch.dispatch_id, Some(approval_id.as_str())),
        )
        .await;
    }

    /// File a previously rendered, fenced running step. A run already counted
    /// its fire; every failure here settles without incrementing that counter.
    pub(super) async fn gate_step_on_approval(
        &self, rule: &AutopilotRuleRow, run: &crate::autopilot_store::AutopilotRunRow,
        frozen: gate::FrozenAction, fields: &serde_json::Map<String, Value>,
        lease_owner: &str, now: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), String> {
        let actions = super::runs::steps_action(rule)
            .map_err(|_| DEPARTMENT_CONTAINMENT_SKIP.to_string())?;
        let step = usize::try_from(run.step_index).ok().and_then(|index| actions.get(index))
            .ok_or(DEPARTMENT_CONTAINMENT_SKIP)?;
        if let crate::autopilot_scope::ScopeDecision::Deny { .. } =
            crate::autopilot_scope::check(&self.home_dir, rule, Some(step), fields, run.event_origin())
        { return Err(DEPARTMENT_CONTAINMENT_SKIP.into()); }
        let broker = self.approval_broker.as_ref().ok_or("核准服務沒有接上")?;
        let odoo=run.event_name==crate::odoo_events::assignee::TRIGGER;
        let frozen=if odoo {crate::odoo_events::assignee::for_card(&frozen,fields)?}else{frozen};
        let dispatch = FrozenDispatch {
            dispatch_id: uuid::Uuid::new_v4().to_string(),
            rule_id: run.rule_id.clone(), rule_name: run.rule_name.clone(),
            rule_hash: run.rule_hash.clone(), event: run.event_name.clone(),
            event_ref: run.event_ref.clone(),
            source_agent: if odoo && fields.contains_key("authorization"){None}else{fields.get("agent_id").and_then(Value::as_str).map(str::to_owned)},
            action: frozen,
        };
        let ttl = crate::approval::DEFAULT_TTL_SECONDS;
        let latest = gate::latest_execution_at(chrono::Utc::now(), ttl);
        let payload = dispatch.approval_payload(&latest);
        if let Some(detail) = approval_payload_refusal(&payload) { return Err(detail); }
        let dedupe = gate::step_dispatch_dedupe_key(&run.rule_id, &run.rule_hash, &run.run_id, run.step_index);
        let mut ledger = dispatch.ledger_row(&now.to_rfc3339(), &dedupe);
        ledger.run_id = Some(run.run_id.clone());
        ledger.step_index = Some(run.step_index);
        match self.store.insert_dispatch(&ledger).await {
            Ok(true) => {}
            other => {
                // Both the recent-event dedupe and the permanent run/step
                // UNIQUE constraint land here. Never request another card.
                if let Some(existing) = self.store.get_step_dispatch(&run.run_id, run.step_index).await? {
                    if existing.state == DISPATCH_AWAITING && existing.rule_id == run.rule_id
                        && existing.rule_hash == run.rule_hash && existing.approval_id.is_some()
                    {
                        // A duplicate may reuse only an already atomic binding.
                        // Never repair an unbound awaiting row after the fact.
                        let (fence, _) = self.store.fence_rule(&run.rule_id).await?;
                        let bound = fence.approval_run(&run.run_id, run.step_index, &existing.dispatch_id)?;
                        fence.release()?;
                        if bound.is_some() { return Ok(()); }
                    }
                    if matches!(existing.state.as_str(), DISPATCH_REQUESTING | DISPATCH_AWAITING) {
                        self.settle_with(&existing, &existing.state, RESULT_APPROVAL_ERROR,
                            "這個步驟已有核准紀錄，但狀態不允許繼續送審", true, false).await;
                    }
                }
                return Err(match other {
                    Err(error) => format!("無法寫入核准紀錄：{error}"),
                    _ => "這個步驟已有核准紀錄，但狀態不允許繼續送審".into(),
                });
            }
        }
        let filed: Result<(), String> = async {
            let summary = format!("（第 {} 步）{}", run.step_index + 1, dispatch.summary(&latest));
            let approval_id = broker.request(gate::REQUESTER, gate::ACTION_KIND, &summary, payload, ttl)
                .await.map_err(|e| format!("無法建立核准單：{e}"))?;
            ledger.approval_id = Some(approval_id.to_string());
            match self.store.bind_step_dispatch_awaiting(&ledger.dispatch_id, approval_id.as_str(),
                &run.run_id, run.step_index, lease_owner, chrono::Utc::now(), StepApprovalBindMode::Filing).await
            {
                Ok(true) => ledger.state = DISPATCH_AWAITING.into(),
                other => {
                    let _ = broker.withdraw(&approval_id, "system:autopilot_ledger_error").await;
                    return Err(format!("核准單已撤回：無法更新核准紀錄（{other:?}）"));
                }
            }
            Ok(())
        }.await;
        if let Err(detail) = &filed {
            if let Some(id) = &ledger.approval_id {
                let _ = broker.withdraw(&ApprovalId::from(id.clone()), "system:autopilot_ledger_error").await;
            }
            self.settle_with(&ledger, &ledger.state, RESULT_APPROVAL_ERROR, detail, true, false).await;
        } else {
            self.activity(gate::ACTIVITY_AWAITING,
                format!("自動化規則「{}」第 {} 步等待管理員核准", rule.name, run.step_index + 1),
                json_meta(&rule.id, &ledger.dispatch_id, ledger.approval_id.as_deref())).await;
        }
        filed
    }

    // ── Resumer ─────────────────────────────────────────────

    /// One pass over `awaiting` ledger rows: settle denied / expired cards
    /// and execute approved ones. Returns how many rows changed state.
    /// Callers run it only in the process holding the gateway lock.
    pub(crate) async fn resume_approvals_once(&self) -> usize {
        let Some(broker) = self.approval_broker.clone() else { return 0 };
        let rows = match self.store.list_dispatches(DISPATCH_AWAITING, gate::RESUME_BATCH).await {
            Ok(rows) => rows,
            Err(e) => {
                warn!(error = %e, "autopilot: could not read the approval ledger");
                return 0;
            }
        };
        let mut changed = 0;
        for row in rows {
            if self.advance_dispatch(&broker, row).await {
                changed += 1;
            }
        }
        changed
    }

    async fn advance_dispatch(&self, broker: &ApprovalBroker, row: AutopilotDispatchRow) -> bool {
        let Some(approval_id) = row.approval_id.clone() else {
            return self
                .settle(&row, DISPATCH_AWAITING, RESULT_APPROVAL_ERROR, "核准紀錄沒有核准單編號，動作沒有執行", true)
                .await;
        };
        let id = ApprovalId::from(approval_id);
        let rec = match broker.get(&id).await {
            Ok(Some(rec)) => rec,
            Ok(None) => {
                return self
                    .settle(&row, DISPATCH_AWAITING, RESULT_APPROVAL_ERROR, "核准單不存在，動作沒有執行", true)
                    .await;
            }
            Err(e) => {
                // Transient store error: try again on the next tick.
                warn!(dispatch_id = %row.dispatch_id, error = %e, "autopilot: approval read failed");
                return false;
            }
        };
        match rec.status {
            ApprovalStatus::Pending => {
                if let Ok(card) = self.card_matches(&row, &rec)
                    && matches!(card.action, gate::FrozenAction::CreateTask { .. } | gate::FrozenAction::DraftMail { .. })
                {
                    match self.store.get_rule(&row.rule_id).await {
                        Err(_) => return false,
                        Ok(Some(rule)) if rule.enabled && gate::rule_revision_hash(&rule) == row.rule_hash => {}
                        _ => {
                            // A concurrent approval still goes through the execution fence.
                            if !matches!(broker.withdraw(&id, "system:autopilot_stale").await, Ok(true)) {
                                return false;
                            }
                            return self.settle(&row, DISPATCH_AWAITING, RESULT_STALE,
                                "規則或執行帳號已變更，已撤回核准單", true).await;
                        }
                    }
                }
                // Expiry = deny: let the broker flip a stale card; the next
                // tick settles it as `expired`.
                if rec.is_stale(chrono::Utc::now()) {
                    let _ = broker.poll(&id).await;
                }
                false
            }
            ApprovalStatus::Denied => {
                let who = rec.decided_by.as_deref().unwrap_or("unknown");
                self.settle(&row, DISPATCH_AWAITING, RESULT_DENIED, &format!("核准被拒絕（{who}），動作沒有執行"), false)
                    .await
            }
            ApprovalStatus::Expired => {
                self.settle(&row, DISPATCH_AWAITING, RESULT_EXPIRED, "核准逾時，視同拒絕，動作沒有執行", false)
                    .await
            }
            ApprovalStatus::Invalidated => {
                let why = rec.invalidated_reason.as_deref().unwrap_or("unknown");
                self.settle(&row, DISPATCH_AWAITING, RESULT_DENIED, &format!("核准單已失效（{why}），動作沒有執行"), false)
                    .await
            }
            ApprovalStatus::Answered => {
                self.settle(&row, DISPATCH_AWAITING, RESULT_APPROVAL_ERROR, "核准單狀態不符，動作沒有執行", true)
                    .await
            }
            ApprovalStatus::Approved => self.execute_approved(broker, &row, &rec).await,
        }
    }

    /// Execute one approved card's frozen action — at most once.
    async fn execute_approved(
        &self,
        broker: &ApprovalBroker,
        row: &AutopilotDispatchRow,
        rec: &ApprovalRecord,
    ) -> bool {
        // 1. The card must carry exactly the dispatch the ledger froze.
        let dispatch = match self.card_matches(row, rec) {
            Ok(d) => d,
            Err(why) => {
                self.retire(broker, rec, row, "mismatch").await;
                return self.settle(row, DISPATCH_AWAITING, RESULT_APPROVAL_ERROR, &why, true).await;
            }
        };
        // Serialize this draft with recovery. No SQLite or authority lease
        // is held across account discovery or the external draft operation.
        let mut mail_provider: Option<Arc<dyn draft_mail::Provider>> = None;
        let _draft_lock = if let gate::FrozenAction::DraftMail { draft } = &dispatch.action {
            let Ok(lock) = draft_mail::claimed(&self.home_dir, &row.dispatch_id) else { return false; };
            if row.detail.is_some() {
                self.retire(broker, rec, row, "unexpected_receipt").await;
                return self.settle(row, DISPATCH_AWAITING, RESULT_UNCERTAIN, "草稿已有結果紀錄，請核對信箱", true).await;
            }
            if !draft_mail::belongs(row, draft) || decision_window_check(rec, chrono::Utc::now()).is_err() {
                self.retire(broker, rec, row, "invalid_draft").await;
                return self.settle(row, DISPATCH_AWAITING, RESULT_STALE, "草稿核准已過期或不符", true).await;
            }
            Some(lock)
        } else { None };
        // Read without a writer transaction. The fence below must see this
        // same revision before the single account snapshot can be used.
        let authority = if let Some(index) = row.step_index.filter(|_| row.run_id.is_some()) {
            let rule = match self.store.get_rule(&row.rule_id).await {
                Ok(Some(rule)) if rule.enabled && gate::rule_revision_hash(&rule) == row.rule_hash => rule,
                Err(_) => return false,
                _ => {
                    self.retire(broker, rec, row, "stale").await;
                    return self.settle(row, DISPATCH_AWAITING, RESULT_STALE,
                        "規則或執行帳號已變更，動作沒有執行", true).await;
                }
            };
            let Ok(actions) = super::runs::steps_action(&rule) else {
                self.retire(broker, rec, row, "invalid_action").await;
                return self.settle(row, DISPATCH_AWAITING, RESULT_APPROVAL_ERROR,
                    "無法確認規則步驟，動作沒有執行", true).await;
            };
            if let gate::FrozenAction::DraftMail { draft } = &dispatch.action {
                let authorized = match self.task_authority(&rule, &actions, index, true).await {
                    Ok(Some(proof)) => proof.dashboard_admin(rec.decided_by.as_deref())
                        && usize::try_from(index).ok().and_then(|i| actions.get(i)).is_some_and(|step|
                            step["provider"] == draft.provider && step["mailbox"] == draft.mailbox
                            && step["target_agent"] == draft.target_agent && step["to"] == draft.to
                            && draft_mail::identity(&self.home_dir, step).ok().as_ref() == Some(&draft.identity_digest))
                        && gate::task_owner(&rule) == Some(draft.owner_user_id.as_str()),
                    Err(task_action::AccessFailure::Retry(_)) => return false,
                    _ => false,
                };
                if authorized {
                    #[cfg(test)]
                    { mail_provider = self.synthetic_drafts.clone(); }
                    #[cfg(not(test))]
                    { mail_provider = draft_mail::provider(&self.home_dir, draft).await.ok()
                        .map(|api| Arc::new(api) as Arc<dyn draft_mail::Provider>); }
                }
                if mail_provider.is_none() {
                    self.retire(broker, rec, row, "mail_denied").await;
                    return self.settle(row, DISPATCH_AWAITING, RESULT_FAILURE, "無法核對草稿信箱或授權", true).await;
                }
            }
            match self.task_authority(&rule, &actions, index, true).await {
                Ok(proof) => proof,
                Err(task_action::AccessFailure::Retry(error)) => {
                    warn!(%error, "autopilot: task authority unavailable before approval claim");
                    return false;
                }
                Err(task_action::AccessFailure::Denied(_)) => {
                    self.retire(broker, rec, row, "scope_denied").await;
                    if matches!(&dispatch.action, gate::FrozenAction::CreateTask { .. }) {
                        return self.settle(row, DISPATCH_AWAITING, RESULT_FAILURE,
                            "建立任務的交辦權限不足，動作沒有執行", false).await;
                    }
                    return self.settle(row, DISPATCH_AWAITING, RESULT_SKIPPED,
                        DEPARTMENT_CONTAINMENT_SKIP, false).await;
                }
            }
        } else { None };
        // 2. Single-use claim of the ledger row.
        match self.store.transition_dispatch(&row.dispatch_id, DISPATCH_AWAITING, DISPATCH_EXECUTING).await {
            Ok(true) => {}
            Ok(false) => return false,
            Err(e) => {
                warn!(dispatch_id = %row.dispatch_id, error = %e, "autopilot: could not claim approved dispatch");
                return false;
            }
        }
        #[cfg(test)]
        {
            let hook = self.after_claim_hook.lock().unwrap_or_else(|p| p.into_inner()).take();
            if let Some(hook) = hook {
                hook();
            }
        }
        // 3. Final checks under the rule fence (M2): rule update / delete /
        //    disable — in this process or any other — waits until the
        //    approval is consumed, so nothing can change between the check
        //    and the point of no return.
        let (fence, rule) = match self.store.fence_rule(&row.rule_id).await {
            Ok(taken) => taken,
            Err(e) => {
                drop(authority);
                // Cannot tell: release the claim (nothing consumed, nothing
                // ran) and retry on the next tick.
                warn!(dispatch_id = %row.dispatch_id, error = %e, "autopilot: rule fence failed before execution");
                let _ = self
                    .store
                    .transition_dispatch(&row.dispatch_id, DISPATCH_EXECUTING, DISPATCH_AWAITING)
                    .await;
                return false;
            }
        };
        // 3a. The rule must still exist, be enabled and be the frozen revision.
        let stale = match &rule {
            None => Some("規則在核准後被刪除"),
            Some(rule) if !rule.enabled => Some("規則在送審後被停用"),
            Some(rule) if gate::rule_revision_hash(rule) != row.rule_hash => Some("規則在送審後被修改"),
            Some(_) => None,
        };
        if let Some(why) = stale {
            drop(fence);
            drop(authority);
            self.retire(broker, rec, row, "stale").await;
            return self
                .settle(row, DISPATCH_EXECUTING, RESULT_STALE, &format!("{why}，已核准的動作沒有執行"), true)
                .await;
        }
        // 3b. The approval is acted on within the execution window after
        //     the decision (and never with a decision time in the future).
        if let Err(why) = decision_window_check(rec, chrono::Utc::now()) {
            drop(fence);
            drop(authority);
            self.retire(broker, rec, row, "too_old").await;
            return self.settle(row, DISPATCH_EXECUTING, RESULT_EXPIRED, why, true).await;
        }
        // 3c. The rule's circuit breaker, as it is now.
        if self.breaker_blocks_execution(&row.rule_id).await {
            drop(fence);
            drop(authority);
            self.retire(broker, rec, row, "breaker_open").await;
            return self
                .settle(
                    row,
                    DISPATCH_EXECUTING,
                    RESULT_BREAKER_OPEN,
                    "這條規則的斷路器在執行時是開啟的（疑似觸發迴圈），已核准的動作沒有執行",
                    true,
                )
                .await;
        }
        // 3d. Autonomy pauses still narrow at execution time.
        if let Err(pause) = self.autonomy_check_frozen(&dispatch) {
            drop(fence);
            drop(authority);
            self.retire(broker, rec, row, "autonomy_paused").await;
            return self.settle(row, DISPATCH_EXECUTING, RESULT_SKIPPED, &pause, false).await;
        }
        // 3e. Run cancellation and department scope narrow an approval too.
        // All run facts come from the fence connection, never the store mutex.
        let rule = rule.as_ref().expect("unchanged rule checked above");
        let mut task_run = None;
        let scope = if let Some(run_id) = &row.run_id {
            let run = match row.step_index.map(|index| fence.approval_run(run_id, index, &row.dispatch_id)).transpose() {
                Ok(run) => run.flatten(),
                Err(error) => {
                    drop(fence);
                    drop(authority);
                    warn!(dispatch_id = %row.dispatch_id, %error, "autopilot: fenced run read deferred");
                    let _ = self.store.transition_dispatch(&row.dispatch_id, DISPATCH_EXECUTING, DISPATCH_AWAITING).await;
                    return false;
                }
            };
            let Some(run) = run.filter(|run| run.rule_id == row.rule_id && run.rule_hash == row.rule_hash
                && run.owner_department == rule.owner_department) else {
                drop(fence);
                drop(authority);
                self.retire(broker, rec, row, "stale_run").await;
                return self.settle(row, DISPATCH_EXECUTING, RESULT_STALE,
                    "流程已取消或已變更，已核准的步驟沒有執行", true).await;
            };
            let fields = serde_json::from_str::<serde_json::Map<String, Value>>(&run.fields_json);
            let actions = super::runs::steps_action(rule);
            match (fields, actions) {
                (Ok(fields), Ok(actions)) => {
                    let step = usize::try_from(run.step_index).ok().and_then(|index| actions.get(index));
                    let needs_proof = actions.iter().take(usize::try_from(run.step_index).unwrap_or_default().saturating_add(1))
                        .any(|action| matches!(action["type"].as_str(), Some("create_task" | "draft_mail")));
                    if needs_proof != authority.is_some() {
                        drop(fence);
                        drop(authority);
                        self.retire(broker, rec, row, "scope_denied").await;
                        return self.settle(row, DISPATCH_EXECUTING, RESULT_SKIPPED,
                            DEPARTMENT_CONTAINMENT_SKIP, false).await;
                    }
                    if step.is_some_and(|s| s["type"] == "draft_mail")
                        || matches!(&dispatch.action, gate::FrozenAction::DraftMail { .. }) {
                        let exact = if let (Some(step), gate::FrozenAction::DraftMail { draft }) = (step, &dispatch.action) {
                            let perception = sanitize_perception_fields(&fields, &self.home_dir);
                            let effective = perception.as_ref().map(|(f, _)| f).unwrap_or(&fields);
                            let banner = perception.as_ref().and_then(|(_, b)| b.as_deref());
                            let matches = match fence.matches_intent(&run, &draft_mail::binding(draft), "draft_mail") {
                                Ok(value) => value,
                                Err(_) => {
                                    drop(fence);
                                    drop(authority);
                                    let _ = self.store.transition_dispatch(&row.dispatch_id, DISPATCH_EXECUTING, DISPATCH_AWAITING).await;
                                    return false;
                                }
                            };
                            matches && mail_provider.is_some()
                                && authority.as_ref().is_some_and(|p| p.dashboard_admin(rec.decided_by.as_deref()))
                                && draft_mail::prepare(&self.home_dir, rule, &run, step, effective, banner)
                                    .as_ref().ok() == Some(&dispatch.action)
                        } else { false };
                        if !exact {
                            drop(fence);
                            drop(authority);
                            self.retire(broker, rec, row, "draft_changed").await;
                            return self.settle(row, DISPATCH_EXECUTING, RESULT_STALE, "郵件草稿或授權已變更", true).await;
                        }
                    }
                    if let gate::FrozenAction::CreateTask { owner_user_id, .. } = &dispatch.action {
                        let binding = task_action::intent(&dispatch.action, true).ok()
                            .and_then(|value| serde_json::to_string(&value).ok());
                        let matches = match binding.map(|value| fence.matches_task_intent(&run, &value)).transpose() {
                            Ok(value) => value == Some(true),
                            Err(error) => {
                                drop(fence);
                                drop(authority);
                                warn!(dispatch_id = %row.dispatch_id, %error, "autopilot: task binding read deferred");
                                let _ = self.store.transition_dispatch(&row.dispatch_id, DISPATCH_EXECUTING, DISPATCH_AWAITING).await;
                                return false;
                            }
                        };
                        if gate::task_owner(rule) != Some(owner_user_id.as_str())
                            || !step.is_some_and(|s| s["type"] == "create_task" && crate::approval::rule_requires_approval(s))
                            || !matches
                        {
                            drop(fence);
                            drop(authority);
                            self.retire(broker, rec, row, "stale").await;
                            return self.settle(row, DISPATCH_EXECUTING, RESULT_STALE,
                                "建立任務的執行帳號或內容已變更", true).await;
                        }
                        task_run = Some(run.clone());
                    }
                    match step {
                        Some(step) => crate::autopilot_scope::check(&self.home_dir, rule, Some(step), &fields, run.event_origin()),
                        None => crate::autopilot_scope::ScopeDecision::Deny { reason: "step missing".into() },
                    }
                }
                _ => crate::autopilot_scope::ScopeDecision::Deny { reason: "run fields or action unreadable".into() },
            }
        } else {
            crate::autopilot_scope::check(&self.home_dir, rule, None, &serde_json::Map::new(), EventOrigin::external())
        };
        if let crate::autopilot_scope::ScopeDecision::Deny { .. } = scope {
            drop(fence);
            drop(authority);
            self.retire(broker, rec, row, "scope_denied").await;
            return self.settle(row, DISPATCH_EXECUTING, RESULT_SKIPPED, DEPARTMENT_CONTAINMENT_SKIP, false).await;
        }
        // 4. Consume the approval (approved → invalidated) — the point of no
        //    return — still under the fence.
        let reason = format!("{}{}", gate::CONSUMED_PREFIX, row.dispatch_id);
        let protected = authority.is_some();
        let consumed = broker.consume_autopilot_approval_with(rec, &reason, |tx| {
            match (&authority, &task_run, &dispatch.action) {
                (Some(proof), Some(run), gate::FrozenAction::CreateTask { .. }) => {
                    self.publish_approved_task(rule, run, &dispatch.action, proof, tx).map(Some)
                }
                (_, _, gate::FrozenAction::CreateTask { .. }) => Err("missing approved task binding".into()),
                (Some(proof), _, _) => proof.publish(|| crate::approval::commit_live_write(tx)).map(|_| None),
                (None, _, _) => crate::approval::commit_live_write(tx).map(|_| None),
            }
        }).await;
        if let Err(e) = fence.release() {
            // Nothing was written under the fence; the decision stands.
            warn!(dispatch_id = %row.dispatch_id, error = %e, "autopilot: rule fence release failed");
        }
        drop(authority);
        let task_id = match consumed {
            Ok(Some(task_id)) => task_id,
            Ok(None) => {
                return self
                    .settle(row, DISPATCH_EXECUTING, RESULT_APPROVAL_ERROR, "核准單已被使用或已變更，動作沒有執行", true)
                    .await;
            }
            Err(e) if protected => {
                // A pre-commit refusal leaves the card approved. Only that
                // state can be reclaimed. A consumed card needs exact recovery.
                warn!(error = %e, "autopilot: rechecking task-backed approval after publication error");
                match broker.get(&rec.id).await {
                    Ok(Some(current)) if current.status == ApprovalStatus::Approved => {
                        let _ = self.store.transition_dispatch(&row.dispatch_id, DISPATCH_EXECUTING, DISPATCH_AWAITING).await;
                    }
                    Err(_) => {}
                    _ => {
                        drop(_draft_lock);
                        self.recover_executing(broker, row).await;
                    }
                }
                return false;
            }
            Err(e) => {
                return self
                    .settle(row, DISPATCH_EXECUTING, RESULT_APPROVAL_ERROR, &format!("無法使用核准單：{e}"), true)
                    .await;
            }
        };
        if row.event_name==crate::odoo_events::assignee::TRIGGER {
            // Only a permission receipt. The durable runner must still seal the
            // exact message and the dispatcher must perform the live ACL read.
            return self.settle(row,DISPATCH_EXECUTING,RESULT_SUCCESS,"已核准，待派發前複驗",false).await;
        }
        // 5. Task publication was staged before consumption. No authority
        // lease spans an external notification or other unbounded delivery.
        let who = rec.decided_by.as_deref().unwrap_or("unknown");
        let queue_id = row.run_id.as_deref().zip(row.step_index)
            .map(|(run_id, index)| super::runs::queue_id(run_id, index));
        if let gate::FrozenAction::DraftMail { draft } = &dispatch.action {
            let saved = match mail_provider {
                Some(api) => draft_mail::save(&self.store, row, draft, api.as_ref()).await,
                None => Err("missing draft provider".into()),
            };
            return match saved {
                Ok(detail) => self.settle(row, DISPATCH_EXECUTING, RESULT_SUCCESS, &detail, false).await,
                Err(_) => self.settle(row, DISPATCH_EXECUTING, RESULT_UNCERTAIN,
                    "草稿結果未確認，請核對信箱。不會自動重建或寄送。", true).await,
            };
        }
        let outcome = if task_id.is_some() {
            Ok(task_id)
        } else {
            self.perform_action_with_queue_id(&dispatch.action, queue_id.as_deref(), chrono::Utc::now(), Some(rule)).await.map(|()| None)
        };
        let (result, detail) = match &outcome {
            Ok(Some(task_id)) => (RESULT_SUCCESS, format!("已由 {who} 核准，任務 {task_id}")),
            Ok(None) => (RESULT_SUCCESS, format!("已由 {who} 核准並執行（{}）", row.event_name)),
            Err(e) => (RESULT_FAILURE, format!("已由 {who} 核准，但執行失敗：{e}")),
        };
        info!(
            dispatch_id = %row.dispatch_id,
            rule_id = %row.rule_id,
            approval_id = %rec.id,
            result,
            "autopilot: approved action executed"
        );
        // The `autopilot_triggered` Activity entry is written by the outbox
        // right after the settle (one per dispatch, re-driven after a crash).
        self.settle(row, DISPATCH_EXECUTING, result, &detail, false).await
    }

    fn card_matches(&self, row: &AutopilotDispatchRow, rec: &ApprovalRecord) -> Result<FrozenDispatch, String> {
        if rec.action_kind != gate::ACTION_KIND || rec.agent_id != gate::REQUESTER {
            return Err("核准單種類不符，動作沒有執行".into());
        }
        if row.approval_id.as_deref() != Some(rec.id.as_str()) {
            return Err("核准單與核准紀錄不符，動作沒有執行".into());
        }
        gate::verify_card_payload(row, &rec.payload).map_err(|e| format!("核准內容與送審內容不符（{e}），動作沒有執行"))
    }

    /// Global pause, the target employee and the employee whose event caused
    /// the fire — the same three checks the immediate path makes.
    fn autonomy_check_frozen(&self, dispatch: &FrozenDispatch) -> Result<(), String> {
        use duduclaw_core::autonomy_gate::{self, AutonomyPath};
        autonomy_gate::check_global(&self.home_dir, AutonomyPath::Autopilot)
            .map_err(|pause| format!("autonomy paused: {pause}"))?;
        for agent in [dispatch.action.target_agent(), dispatch.source_agent.as_deref()]
            .into_iter()
            .flatten()
        {
            // A redacted card has no employee identity. The live owner's
            // actual employee is checked by scope under the rule fence below.
            if dispatch.event==crate::odoo_events::assignee::TRIGGER && agent=="$odoo_assignee"{continue;}
            autonomy_gate::check(&self.home_dir, agent, AutonomyPath::Autopilot)
                .map_err(|pause| format!("autonomy paused: {pause}"))?;
        }
        Ok(())
    }

    /// Retire an approved card without executing it (best effort: the ledger
    /// row is settled either way, and no other path executes the card).
    async fn retire(&self, broker: &ApprovalBroker, rec: &ApprovalRecord, row: &AutopilotDispatchRow, why: &str) {
        let reason = format!("{}{why}:{}", gate::RETIRED_PREFIX, row.dispatch_id);
        if let Err(e) = broker.consume_autopilot_approval(rec, &reason).await {
            warn!(approval_id = %rec.id, error = %e, "autopilot: could not retire approval card");
        }
    }

    // ── Boot recovery ───────────────────────────────────────

    /// Settle ledger rows a previous gateway process left half-way, then
    /// re-drive every outcome announcement still owed. Runs once at engine
    /// start, in the process holding the gateway lock, before the resumer:
    /// no execution of this process is in flight yet.
    pub(crate) async fn recover_approval_dispatches(&self) {
        if let Some(broker) = self.approval_broker.clone() {
            // Crashed between "ledger row written" and "approval id recorded".
            if let Ok(rows) = self.store.list_dispatches(DISPATCH_REQUESTING, 500).await {
                for row in rows {
                    self.recover_requesting(&broker, &row).await;
                }
            }
            // Crashed between "claimed" and "settled".
            if let Ok(rows) = self.store.list_dispatches(DISPATCH_EXECUTING, 500).await {
                for row in rows {
                    self.recover_executing(&broker, &row).await;
                }
            }
        }
        // Crashed between "settled" and "announced" (Activity entry / chat
        // push). A bounded number of batches here; whatever is left (or
        // fails now) is picked up by the periodic sweep.
        for _ in 0..20 {
            if self.announce_pending_notices().await < gate::NOTICE_SWEEP_BATCH as usize {
                break;
            }
        }
    }

    async fn recover_requesting(&self, broker: &ApprovalBroker, row: &AutopilotDispatchRow) {
        let cards = match broker.autopilot_cards_for_dispatch(&row.dispatch_id).await {
            Ok(cards) => cards,
            Err(e) => {
                warn!(dispatch_id = %row.dispatch_id, error = %e, "autopilot: recovery could not read approvals");
                return;
            }
        };
        let matching: Vec<&ApprovalRecord> = cards
            .iter()
            .filter(|rec| rec.agent_id == gate::REQUESTER && gate::verify_card_payload(row, &rec.payload).is_ok())
            .collect();
        if let [only] = matching.as_slice() {
            let bound = match (row.run_id.as_deref(), row.step_index) {
                (Some(run_id), Some(index)) => self.store.bind_step_dispatch_awaiting(
                    &row.dispatch_id, only.id.as_str(), run_id, index, super::runs::lease_owner(),
                    chrono::Utc::now(), StepApprovalBindMode::Recovery).await,
                (None, None) => self.store.mark_dispatch_awaiting(&row.dispatch_id, only.id.as_str()).await,
                _ => Ok(false),
            };
            if let Ok(true) = bound {
                info!(dispatch_id = %row.dispatch_id, "autopilot: recovered an approval filed before a restart");
                return;
            }
        }
        // No card (it was never filed) or an ambiguous set: nothing ran and
        // nothing may run from these cards.
        for rec in &cards {
            if rec.status == ApprovalStatus::Pending {
                let _ = broker.withdraw(&rec.id, "system:autopilot_recovery").await;
            } else if rec.status == ApprovalStatus::Approved {
                self.retire(broker, rec, row, "recovery").await;
            }
        }
        self.settle(row, DISPATCH_REQUESTING, RESULT_APPROVAL_ERROR, "閘道在送審途中中斷，這次觸發沒有執行", true)
            .await;
    }

    async fn recover_executing(&self, broker: &ApprovalBroker, row: &AutopilotDispatchRow) {
        let mail = serde_json::from_str::<Value>(&row.frozen_json)
            .is_ok_and(|v| v["action"]["type"] == "draft_mail");
        let _draft_lock = if mail {
            let Ok(lock) = draft_mail::claimed(&self.home_dir, &row.dispatch_id) else { return; };
            Some(lock)
        } else { None };
        let fresh;
        let row = if mail {
            let Ok(Some(live)) = self.store.get_dispatch(&row.dispatch_id).await else { return; };
            if live.state != DISPATCH_EXECUTING { return; }
            fresh = live;
            &fresh
        } else { row };
        let rec = match row.approval_id.as_deref() {
            Some(id) => match broker.get(&ApprovalId::from(id.to_string())).await {
                Ok(rec) => rec,
                Err(e) => {
                    warn!(dispatch_id = %row.dispatch_id, error = %e, "autopilot: recovery could not read approval");
                    return;
                }
            },
            None => None,
        };
        let consumed = format!("{}{}", gate::CONSUMED_PREFIX, row.dispatch_id);
        match rec {
            // Nothing runs before the consume: the action never started.
            // Back to awaiting; the resumer re-checks everything (including
            // the execution window).
            Some(rec) if rec.status == ApprovalStatus::Approved => {
                if mail && row.detail.is_some() {
                    self.retire(broker, &rec, row, "unexpected_receipt").await;
                    self.settle(row, DISPATCH_EXECUTING, RESULT_UNCERTAIN, "核准和草稿紀錄不符，請核對信箱", true).await;
                    return;
                }
                let restored = self
                    .store
                    .transition_dispatch(&row.dispatch_id, DISPATCH_EXECUTING, DISPATCH_AWAITING)
                    .await;
                if let Err(error) = &restored {
                    warn!(%error, "autopilot: unconsumed approval still needs recovery");
                    return;
                }
                if !matches!(restored, Ok(true)) {
                    self.retire(broker, &rec, row, "recovery").await;
                    self.settle(row, DISPATCH_EXECUTING, RESULT_APPROVAL_ERROR,
                        "無法恢復核准紀錄與流程的連結，動作沒有執行", true).await;
                    return;
                }
                info!(dispatch_id = %row.dispatch_id, "autopilot: approved action had not started before the restart; it is re-checked and may run once");
            }
            // Consumed by this dispatch: the action may have run. Never again.
            Some(rec)
                if rec.status == ApprovalStatus::Invalidated
                    && rec.invalidated_reason.as_deref() == Some(consumed.as_str()) =>
            {
                if row.event_name==crate::odoo_events::assignee::TRIGGER && self.card_matches(row,&rec).is_ok() {
                    self.settle(row,DISPATCH_EXECUTING,RESULT_SUCCESS,"已核准，待派發前複驗",false).await;
                    return;
                }
                if let Ok(card) = self.card_matches(row, &rec)
                    && let gate::FrozenAction::DraftMail { draft } = &card.action
                    && draft_mail::confirmed(row, draft)
                {
                    let steps = match self.store.list_run_steps(&draft.run_id).await {
                        Ok(steps) => steps,
                        Err(_) => return,
                    };
                    let bound = steps.iter().any(|s| s.step_index == draft.step_index && s.step_type == "draft_mail"
                        && s.dispatch_id.as_deref() == Some(row.dispatch_id.as_str())
                        && s.detail.as_deref() == Some(draft_mail::binding(draft).as_str()));
                    if bound {
                        self.settle(row, DISPATCH_EXECUTING, RESULT_SUCCESS, row.detail.as_deref().unwrap_or_default(), false).await;
                        return;
                    }
                }
                if let Ok(card) = self.card_matches(row, &rec)
                    && let Ok(intent) = task_action::intent(&card.action, true)
                    && let Some((run_id, index)) = row.run_id.as_deref().zip(row.step_index)
                {
                    let run = match self.store.get_run(run_id).await {
                        Ok(run) => run,
                        Err(error) => {
                            warn!(%error, "cannot recover automation task run");
                            return;
                        }
                    };
                    match self.task_store.autopilot_task_receipt(run_id, index).await {
                        Ok(Some(receipt)) if run.as_ref().is_some_and(|run|
                            run.rule_id == row.rule_id && run.rule_hash == row.rule_hash
                            && run.step_index == index && intent.digest(run) == receipt.intent_sha256) => {
                            let detail = if receipt.task_exists {
                                format!("已從回執確認任務 {}", receipt.task_id)
                            } else {
                                format!("已從回執確認原任務 {} 曾建立並已移除", receipt.task_id)
                            };
                            self.settle(row, DISPATCH_EXECUTING, RESULT_SUCCESS, &detail, false).await;
                            return;
                        }
                        Ok(_) => {}
                        Err(error) => {
                            warn!(%error, dispatch_id = %row.dispatch_id, "cannot recover an automation task receipt");
                            return;
                        }
                    }
                }
                error!(dispatch_id = %row.dispatch_id, rule_id = %row.rule_id,
                    "autopilot: gateway stopped while an approved action was executing — outcome unknown, not re-run");
                self.settle(
                    row,
                    DISPATCH_EXECUTING,
                    RESULT_UNCERTAIN,
                    "閘道在執行已核准動作時中斷，無法確認是否已執行；不會自動重做",
                    true,
                )
                .await;
            }
            // Retired by this dispatch (stale / paused / breaker) before the crash.
            Some(rec)
                if rec.status == ApprovalStatus::Invalidated
                    && rec
                        .invalidated_reason
                        .as_deref()
                        .is_some_and(|r| r.starts_with(gate::RETIRED_PREFIX) && r.ends_with(row.dispatch_id.as_str())) =>
            {
                self.settle(row, DISPATCH_EXECUTING, RESULT_STALE, "核准後未執行（重新啟動前已判定不執行）", true)
                    .await;
            }
            _ => {
                self.settle(row, DISPATCH_EXECUTING, RESULT_APPROVAL_ERROR, "重新啟動後找不到可用的核准單，動作沒有執行", true)
                    .await;
            }
        }
    }

    // ── Bookkeeping ─────────────────────────────────────────

    /// Settle a ledger row — in ONE transaction with its history row and the
    /// announcements it owes (`AutopilotStore::settle_dispatch`) — then
    /// announce it ([`Self::announce_row`]). `notice`: an Admin must also hear
    /// about this outcome by chat (always true for [`gate::always_noticed`]
    /// outcomes). Returns whether this caller moved the row.
    async fn settle(&self, row: &AutopilotDispatchRow, from: &str, outcome: &str, detail: &str, notice: bool) -> bool {
        self.settle_with(row, from, outcome, detail, notice, false).await
    }

    async fn settle_with(
        &self,
        row: &AutopilotDispatchRow,
        from: &str,
        outcome: &str,
        detail: &str,
        notice: bool,
        count_fire: bool,
    ) -> bool {
        let push = notice || gate::always_noticed(outcome);
        match self
            .store
            .settle_dispatch(&row.dispatch_id, from, outcome, detail, push, count_fire && row.run_id.is_none())
            .await
        {
            Ok(true) => {}
            Ok(false) => return false,
            Err(e) => {
                warn!(dispatch_id = %row.dispatch_id, error = %e, "autopilot: could not settle approval ledger row");
                return false;
            }
        }
        #[cfg(test)]
        {
            if self.crash_after_settle.load(std::sync::atomic::Ordering::SeqCst) {
                return true;
            }
        }
        if row.run_id.is_some() {
            if let Err(error) = self.reconcile_approval_runs_once(chrono::Utc::now()).await {
                warn!(dispatch_id = %row.dispatch_id, %error, "autopilot: approval run reconciliation deferred to next tick");
            }
        }
        self.announce_dispatch(&row.dispatch_id).await;
        true
    }

    /// A gated fire that failed while being filed (its ledger row is still
    /// `requesting`): settle it `approval_error`, counting the fire, with an
    /// Admin notice. If the ledger row cannot be settled, fall back to the
    /// plain history row and the rate-limited trigger-time notice (boot
    /// recovery settles a row left `requesting`).
    async fn settle_fire(&self, rule: &AutopilotRuleRow, ledger: &AutopilotDispatchRow, detail: String) {
        if self
            .settle_with(ledger, DISPATCH_REQUESTING, RESULT_APPROVAL_ERROR, &detail, true, true)
            .await
        {
            return;
        }
        self.record_fire(rule, RESULT_APPROVAL_ERROR, detail.clone()).await;
        self.approval_notice(&rule.id, &rule.name, RESULT_APPROVAL_ERROR, &detail).await;
    }

    // ── Outcome announcements (durable outbox) ──────────────

    /// One batch of the sweep: announce every settled row that still owes
    /// its Activity Feed entry or a due chat push. Returns how many rows it
    /// looked at. Runs only in the process holding the gateway lock — at
    /// boot ([`Self::recover_approval_dispatches`]) and on every resumer tick.
    pub(crate) async fn announce_pending_notices(&self) -> usize {
        let now = chrono::Utc::now().to_rfc3339();
        let rows = match self.store.list_dispatch_notices_due(&now, gate::NOTICE_SWEEP_BATCH).await {
            Ok(rows) => rows,
            Err(e) => {
                warn!(error = %e, "autopilot: could not read owed approval-gate announcements");
                return 0;
            }
        };
        let looked_at = rows.len();
        for row in rows {
            self.announce_row(&row).await;
        }
        looked_at
    }

    async fn announce_dispatch(&self, dispatch_id: &str) {
        match self.store.get_dispatch(dispatch_id).await {
            Ok(Some(row)) => self.announce_row(&row).await,
            Ok(None) => {}
            Err(e) => {
                warn!(dispatch_id, error = %e, "autopilot: could not read a settled dispatch; the sweep announces it")
            }
        }
    }

    /// Write what a settled row still owes: its one Activity Feed entry
    /// (then the best-effort live event), and its chat push. Each is marked
    /// done only after it succeeded; whatever is left stays owed and is
    /// re-driven by the next sweep.
    async fn dispatch_notice_department(&self, row: &AutopilotDispatchRow) -> Result<Option<String>, String> {
        if let Some(run_id) = &row.run_id {
            let run = self.store.get_run(run_id).await.map_err(|_| "scope_denied")?
                .ok_or("scope_denied")?;
            if run.rule_id != row.rule_id || run.rule_hash != row.rule_hash {
                return Err("scope_denied".into());
            }
            return Ok(run.owner_department);
        }
        // Department rules require steps. For legacy single actions the hash
        // binds ownership too, so a changed/deleted rule cannot shed its scope.
        let rule = self.store.get_rule(&row.rule_id).await.map_err(|_| "scope_denied")?
            .ok_or("scope_denied")?;
        if rule.owner_department.is_some() || gate::rule_revision_hash(&rule) != row.rule_hash {
            return Err("scope_denied".into());
        }
        Ok(None)
    }

    async fn announce_row(&self, row: &AutopilotDispatchRow) {
        if row.state != DISPATCH_SETTLED {
            return;
        }
        let allowed = match self.dispatch_notice_department(row).await {
            Ok(department) => crate::autopilot_scope::notice_targets(&self.home_dir, &self.store,
                &row.rule_id, department.as_deref()).await.is_ok(),
            Err(_) => false,
        };
        if !allowed {
            if self.store.deny_dispatch_notice(&row.dispatch_id).await.is_err() {
                warn!("autopilot: scope-denied approval notice could not be settled");
            }
            return;
        }
        let outcome = row.outcome.as_deref().unwrap_or(RESULT_APPROVAL_ERROR);
        let detail = row.detail.as_deref().unwrap_or_default();
        if row.notice_activity_pending {
            self.announce_activity(row, outcome, detail).await;
        }
        if row.notice_push_state.as_deref() == Some(PUSH_PENDING) {
            self.drive_notice_push(row, outcome, detail).await;
        }
    }

    async fn announce_activity(&self, row: &AutopilotDispatchRow, outcome: &str, detail: &str) {
        let (event_type, summary) = gate::outcome_activity(&row.rule_name, outcome, detail);
        let meta = serde_json::json!({
            "rule_id": row.rule_id,
            "dispatch_id": row.dispatch_id,
            "approval_id": row.approval_id,
            "result": outcome,
        });
        let entry = ActivityRow {
            // One per dispatch: a re-drive after a crash inserts nothing.
            id: gate::dispatch_activity_id(&row.dispatch_id),
            event_type: event_type.into(),
            agent_id: "autopilot".into(),
            task_id: None,
            summary,
            // When the outcome was settled, not when it was (re)announced.
            timestamp: row.updated_at.clone(),
            metadata: Some(meta.to_string()),
        };
        if let Err(e) = self.task_store.append_activity_once(&entry).await {
            warn!(dispatch_id = %row.dispatch_id, error = %e,
                "autopilot: outcome Activity entry not written yet; the sweep retries it");
            return;
        }
        match self.store.mark_dispatch_activity_done(&row.dispatch_id).await {
            Ok(true) if event_type == gate::ACTIVITY_BLOCKED => {
                crate::dashboard_feedback::emit_live(&self.home_dir, "autopilot.approval_blocked", meta);
            }
            Ok(_) => {}
            Err(e) => {
                warn!(dispatch_id = %row.dispatch_id, error = %e,
                    "autopilot: could not mark the outcome Activity entry written; the sweep re-checks it")
            }
        }
    }

    /// One attempt of an owed chat push, claimed under a lease so it is never
    /// in flight twice. Limited outcomes are held to one push per rule per
    /// hour (decided before the first attempt).
    async fn drive_notice_push(&self, row: &AutopilotDispatchRow, outcome: &str, detail: &str) {
        let department = match self.dispatch_notice_department(row).await {
            Ok(department) => department,
            Err(_) => {
                let _ = self.store.deny_dispatch_notice(&row.dispatch_id).await;
                return;
            }
        };
        if crate::autopilot_scope::notice_targets(&self.home_dir, &self.store,
            &row.rule_id, department.as_deref()).await.is_err()
        {
            let _ = self.store.deny_dispatch_notice(&row.dispatch_id).await;
            return;
        }
        let id = row.dispatch_id.as_str();
        if row.notice_push_attempts == 0
            && !gate::always_noticed(outcome)
            && !gate::notice_allowed(&self.approval_notices, &row.rule_id, Instant::now())
        {
            debug!(dispatch_id = id, rule_id = %row.rule_id, outcome,
                "autopilot: outcome chat push suppressed (one per rule per hour)");
            if let Err(e) = self.store.finish_dispatch_notice_push(id, PUSH_SUPPRESSED).await {
                warn!(dispatch_id = id, error = %e, "autopilot: could not record a suppressed outcome push");
            }
            return;
        }
        if row.notice_push_attempts >= gate::MAX_NOTICE_PUSH_ATTEMPTS {
            // The last attempt was interrupted before its result was recorded.
            error!(dispatch_id = id, rule_id = %row.rule_id, attempts = row.notice_push_attempts,
                "autopilot: outcome chat push did not succeed in any attempt — giving up (the Activity Feed entry remains)");
            if let Err(e) = self.store.finish_dispatch_notice_push(id, PUSH_GAVE_UP).await {
                warn!(dispatch_id = id, error = %e, "autopilot: could not record a given-up outcome push");
            }
            return;
        }
        let now = chrono::Utc::now();
        let lease = now + chrono::Duration::seconds(gate::NOTICE_PUSH_LEASE_SECS);
        match self
            .store
            .claim_dispatch_notice_push(id, row.notice_push_attempts, &now.to_rfc3339(), &lease.to_rfc3339())
            .await
        {
            Ok(true) => {}
            // Not due yet, or another sweep holds this attempt.
            Ok(false) => return,
            Err(e) => {
                warn!(dispatch_id = id, error = %e, "autopilot: could not claim an outcome push; the sweep retries it");
                return;
            }
        }
        let attempt = row.notice_push_attempts + 1;
        let body = gate::notice_body(&row.rule_name, outcome, detail);
        #[cfg(test)]
        {
            let pusher = self.notice_pusher.lock().unwrap_or_else(|p| p.into_inner()).clone();
            if let Some(pusher) = pusher {
                let result = pusher(&row.rule_id, &body);
                record_notice_push(&self.store, id, attempt, result).await;
                return;
            }
        }
        // Detached: a slow channel never stalls the engine loop. The lease
        // keeps the sweep from starting a second attempt meanwhile.
        let store = self.store.clone();
        let home = self.home_dir.clone();
        let rule_id = row.rule_id.clone();
        let dispatch_id = id.to_string();
        tokio::spawn(async move {
            let result = gate::push_scoped_notice(&home, &store, &rule_id, department.as_deref(), &body).await;
            record_notice_push(&store, &dispatch_id, attempt, result).await;
        });
    }

    /// History row for the fire itself (bumps the rule's trigger counter,
    /// like every pre-v1.82 fire).
    async fn record_fire(&self, rule: &AutopilotRuleRow, result: &str, details: String) {
        let _ = self
            .store
            .append_history(&AutopilotHistoryRow {
                id: uuid::Uuid::new_v4().to_string(),
                rule_id: rule.id.clone(),
                rule_name: rule.name.clone(),
                triggered_at: chrono::Utc::now().to_rfc3339(),
                result: result.to_string(),
                details: Some(details),
            })
            .await;
    }

    async fn activity(&self, event_type: &str, summary: String, metadata: Value) {
        let _ = self
            .task_store
            .append_activity(&ActivityRow {
                id: uuid::Uuid::new_v4().to_string(),
                event_type: event_type.into(),
                agent_id: "autopilot".into(),
                task_id: None,
                summary,
                timestamp: chrono::Utc::now().to_rfc3339(),
                metadata: Some(metadata.to_string()),
            })
            .await;
    }

    /// Trigger-time Admin notice for a gated fire that has no settled ledger
    /// row (no approval service, a payload that cannot be filed, a ledger
    /// write error): an Activity Feed row, a dashboard live event and a
    /// detached chat push — at most one per rule per hour, so a looping rule
    /// cannot flood the Admins. Settled dispatches announce through the
    /// durable outbox instead ([`Self::announce_row`]).
    pub(super) async fn approval_notice(&self, rule_id: &str, rule_name: &str, result: &str, detail: &str) {
        if !gate::always_noticed(result)
            && !gate::notice_allowed(&self.approval_notices, rule_id, Instant::now())
        {
            debug!(rule_id, result, "autopilot: approval notice suppressed (one per rule per hour)");
            return;
        }
        let body = gate::notice_body(rule_name, result, detail);
        let meta = serde_json::json!({ "rule_id": rule_id, "result": result });
        self.activity(gate::ACTIVITY_BLOCKED, body.clone(), meta.clone()).await;
        crate::dashboard_feedback::emit_live(&self.home_dir, "autopilot.approval_blocked", meta);
        let home = self.home_dir.clone();
        let rule_id = rule_id.to_string();
        tokio::spawn(async move {
            let _ = gate::push_admin_notice(&home, &rule_id, &body).await;
        });
    }
}

/// Record the result of one outcome-push attempt: sent / durably queued /
/// nobody reachable ends it; a failure stays pending with the next attempt
/// backed off, or gives up after [`gate::MAX_NOTICE_PUSH_ATTEMPTS`]. If this
/// write fails, the attempt's lease runs out and the sweep tries again.
async fn record_notice_push(store: &AutopilotStore, dispatch_id: &str, attempt: i64, result: NoticePush) {
    let recorded = match result {
        NoticePush::Sent => store.finish_dispatch_notice_push(dispatch_id, PUSH_SENT).await,
        NoticePush::Queued => store.finish_dispatch_notice_push(dispatch_id, PUSH_QUEUED).await,
        NoticePush::ScopeDenied => store.finish_dispatch_notice_push(dispatch_id, "scope_denied").await,
        NoticePush::NoTarget => store.finish_dispatch_notice_push(dispatch_id, PUSH_NO_TARGET).await,
        NoticePush::Failed if attempt >= gate::MAX_NOTICE_PUSH_ATTEMPTS => {
            error!(dispatch_id, attempt,
                "autopilot: outcome chat push failed in every attempt — giving up (the Activity Feed entry remains)");
            store.finish_dispatch_notice_push(dispatch_id, PUSH_GAVE_UP).await
        }
        NoticePush::Failed => {
            let next = (chrono::Utc::now() + gate::notice_push_backoff(attempt)).to_rfc3339();
            warn!(dispatch_id, attempt, next_attempt = %next, "autopilot: outcome chat push failed; it is retried");
            store.defer_dispatch_notice_push(dispatch_id, &next).await
        }
    };
    if let Err(e) = recorded {
        warn!(dispatch_id, error = %e,
            "autopilot: could not record an outcome push result; the attempt is retried after its lease");
    }
}

fn json_meta(rule_id: &str, dispatch_id: &str, approval_id: Option<&str>) -> Value {
    serde_json::json!({ "rule_id": rule_id, "dispatch_id": dispatch_id, "approval_id": approval_id })
}

/// Whether `rec` was decided within the execution window of `now`:
/// `0 <= now - decided_at < gate::APPROVED_EXECUTION_WINDOW_SECS`. A
/// missing, unparseable or future decision time fails closed. (Test helper;
/// the executor uses [`decision_window_check`].)
#[cfg(test)]
pub(super) fn decided_within_window(rec: &ApprovalRecord, now: chrono::DateTime<chrono::Utc>) -> bool {
    decision_window_check(rec, now).is_ok()
}

/// [`decided_within_window`] with the reason for the refusal (history text).
pub(super) fn decision_window_check(
    rec: &ApprovalRecord,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(), &'static str> {
    let Some(at) = rec
        .decided_at
        .as_deref()
        .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
    else {
        return Err("核准時間無法辨識，已核准的動作沒有執行");
    };
    let age = now - at.with_timezone(&chrono::Utc);
    if age < chrono::Duration::zero() {
        return Err("核准時間晚於現在（時鐘異常或紀錄遭改動），已核准的動作沒有執行");
    }
    if age.num_seconds() >= gate::APPROVED_EXECUTION_WINDOW_SECS {
        return Err("核准後超過 15 分鐘才處理，已核准的動作沒有執行");
    }
    Ok(())
}

/// Both filing paths enforce the same credential and review-size boundaries.
fn approval_payload_refusal(payload: &Value) -> Option<String> {
    if !gate::credential_free(payload) {
        Some("動作內容含有金鑰或憑證，不能送審；動作沒有執行".into())
    } else if !gate::payload_within_limit(payload) {
        Some(format!("動作內容超過 {} KiB，無法完整送審；動作沒有執行", gate::MAX_FROZEN_PAYLOAD_BYTES / 1024))
    } else {
        None
    }
}
