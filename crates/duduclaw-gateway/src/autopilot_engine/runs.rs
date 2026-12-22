//! Durable, gateway-owned multi-step execution. A wait is a persisted deadline,
//! never a sleeping task. External notifications with uncertain delivery stop.

use super::*;
use crate::autopilot_webhook::{self, Delivery};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use crate::autopilot_approval::{event_ref, rule_revision_hash, run_dedupe_key};
use crate::autopilot_store::{
    AutopilotRunRow, AutopilotRunStepRow, RunInsertOutcome, RunNext, StepCompletion,
    run_ts, step_idempotency_key, RUN_PENDING, RUN_RUNNING, RUN_AWAITING_APPROVAL,
    STEP_PENDING, STEP_RUNNING, STEP_DONE, STEP_FAILED, STEP_SKIPPED,
};
use crate::autopilot_window::{rule_window_decision, WindowDecision};
use crate::autopilot_store::approval_queue::{Projection, material_hash};

static RUN_LEASE_OWNER: OnceLock<String> = OnceLock::new();

pub(super) fn lease_owner() -> &'static str {
    RUN_LEASE_OWNER.get_or_init(|| format!("{}:{}", std::process::id(), uuid::Uuid::new_v4()))
}

pub(super) fn queue_id(run_id: &str, index: i64) -> String {
    format!("ap-{}", duduclaw_core::truncate_chars(&step_idempotency_key(run_id, index), 32))
}

pub(super) fn steps_action(rule: &AutopilotRuleRow) -> Result<Vec<Value>, String> {
    let action: Value = serde_json::from_str(&rule.action).map_err(|e| format!("invalid action: {e}"))?;
    // Drive single actions use the same durable executor as step envelopes.
    // Keep the original rule/hash; approval and recovery validate that rule.
    if action.get("type").and_then(Value::as_str) != Some("steps") {
        if rule.trigger_event != "drive_file" { return Err("steps envelope required".into()); }
        crate::handlers::validate_rule_action(&action, rule)?;
        return Ok(vec![action]);
    }
    // Reuse write validation: corrupt/legacy rows do not gain runtime authority.
    crate::handlers::validate_rule_action(&action, rule)?;
    action.get("steps").and_then(Value::as_array).cloned().ok_or("steps array required".into())
}

// Only gateway task events and the two private outboxes have reviewed
// identities here. A queued delegate has an exact id and a task has an
// atomic intent receipt. A skill could do arbitrary work after handoff.
pub(super) fn replayable(origin: EventOrigin, rule: &AutopilotRuleRow, event: &str, action: &Value, fields: &serde_json::Map<String, Value>) -> bool {
    origin.is_gateway() && rule.trigger_event == event && rule.sequence.is_none()
        && fields.get("event").and_then(Value::as_str) == Some(event)
        && match event {
            "task_created" | "task_updated" | "task_status_changed" => fields.get("task")
                .and_then(|task| task.get("id")).and_then(Value::as_str).is_some_and(|id| !id.is_empty()),
            crate::approval::lifecycle::CREATED | crate::approval::lifecycle::RESOLVED
            | crate::autopilot_store::budget_events::TRIGGER =>
                fields.get("event_id").and_then(Value::as_str).is_some_and(|id| !id.is_empty()),
            // Immediate delivery-failure rules have a separate receipt, but
            // are outside the reviewed operator-pause replay contract.
            _ => false,
        }
        && action["type"] == "steps" && action.get("screen").is_none()
        && !crate::approval::rule_requires_approval(action)
        && action["steps"].as_array().is_some_and(|steps| !steps.is_empty()
            && steps.iter().all(|step| {
                matches!(step["type"].as_str(), Some("wait" | "delegate" | "create_task"))
                    && step.get("screen").is_none() && !crate::approval::rule_requires_approval(step)
            }))
}

fn run_event_identity_matches(run: &AutopilotRunRow, fields: &serde_json::Map<String, Value>) -> bool {
    if run.event_ref != event_ref(&run.event_name, fields) {
        return false;
    }
    if crate::autopilot_scope::is_protected_trigger(&run.event_name) {
        let Some(id) = fields.get("event_id").and_then(Value::as_str).filter(|id| !id.is_empty()) else {
            return false;
        };
        let delivery = match run.event_name.as_str() {
            crate::approval::lifecycle::CREATED | crate::approval::lifecycle::RESOLVED =>
                DurableDelivery::Approval(id),
            crate::autopilot_store::budget_events::TRIGGER => DurableDelivery::VendorBudget(id),
            crate::autopilot_store::delivery_failures::TRIGGER => DurableDelivery::DeliveryFailure(id),
            crate::odoo_events::assignee::TRIGGER => DurableDelivery::Odoo(id),
            _ => return false,
        };
        run.run_id == delivery.run_id(&run.rule_id) && run.dedupe_key == run.run_id
    } else {
        run.dedupe_key == run_dedupe_key(&run.rule_id, &run.rule_hash, &run.event_name, fields)
    }
}

pub(super) struct QueuePublication<'a> {
    run: &'a AutopilotRunRow,
    proof: Option<&'a TaskAuthority>,
}

fn webhook_rule_current(run: &AutopilotRunRow, rule: &AutopilotRuleRow) -> bool {
    rule.enabled && rule.id == run.rule_id && rule.owner_department.is_none()
        && rule.metadata.is_none() && rule.sequence.is_none() && run.gateway_origin
        && run.detail.as_deref() != Some("autonomy_paused")
        && rule.trigger_event == run.event_name && rule_revision_hash(rule) == run.rule_hash
}

impl AutopilotEngine {
    // Order matches lifecycle writers and the approval dispatcher:
    // authority -> home admission -> rule -> queue -> approval -> account.
    // No seat acquisition under authority, no second shared lease when
    // RM-138 already owns one, no await inside a SQLite publication callback.
    pub(super) async fn publish_run_queue(
        &self, mq: &MessageQueue, msg: &QueueMessage, publication: QueuePublication<'_>, now: DateTime<Utc>,
    ) -> Result<(), String> {
        use duduclaw_core::{authority_coordinator::AuthorityCoordinator, autonomy_gate::{self, AutonomyPath}};
        let QueuePublication { run, proof } = publication;
        let home = &self.home_dir;
        let fields: serde_json::Map<String, Value> =
            serde_json::from_str(&run.fields_json).map_err(|_| "invalid queue event")?;
        let odoo = run.event_name == crate::odoo_events::assignee::TRIGGER;
        if odoo {
            // The dual Odoo read can wait on the provider. Do it before
            // taking any admission lease or database writer.
            if proof.is_some() || !run.gateway_origin || !run_event_identity_matches(run, &fields) {
                return Err("invalid Odoo queue identity".into());
            }
            let snapshot = self.store.get_rule(&run.rule_id).await?.ok_or("queue rule removed")?;
            if !snapshot.enabled || snapshot.trigger_event != run.event_name
                || snapshot.owner_department != run.owner_department || rule_revision_hash(&snapshot) != run.rule_hash
            {
                return Err("queue rule changed".into());
            }
            crate::odoo_events::assignee::recheck(home, &fields, &snapshot).await?;
        }
        #[cfg(test)]
        if let Some(hook) = self.before_queue_admission_hook.lock().unwrap().take() { hook(); }
        let _authority = if proof.is_none() {
            Some(AuthorityCoordinator::new(home).shared().await.map_err(|e| e.to_string())?)
        } else { None };
        let _admission = autonomy_gate::admit(home, &msg.target, AutonomyPath::Autopilot)
            .await.map_err(|e| e.to_string())?;
        let (fence, rule) = self.store.fence_rule(&run.rule_id).await?;
        let rule = rule.ok_or("queue rule removed")?;
        if !rule.enabled || rule_revision_hash(&rule) != run.rule_hash || rule.owner_department != run.owner_department {
            return Err("queue rule changed".into());
        }
        let actions = steps_action(&rule)?;
        let mut step = usize::try_from(run.step_index).ok().and_then(|i| actions.get(i)).cloned()
            .ok_or("invalid queue step")?;
        crate::odoo_events::assignee::bind(&rule, &fields, &mut step)?;
        let step = &step;
        if step["target_agent"].as_str() != Some(msg.target.as_str())
            || !matches!(step["type"].as_str(), Some("delegate" | "run_skill"))
            || crate::approval::rule_requires_approval(step)
        {
            return Err("queue step changed".into());
        }
        let protected = crate::autopilot_scope::is_protected_trigger(&run.event_name);
        let sealed_id = protected.then_some(msg.id.as_str());
        if !protected && msg.id != queue_id(&run.run_id, run.step_index) {
            return Err("queue identity changed".into());
        }
        let action: Value = serde_json::from_str(&rule.action).map_err(|_| "invalid queue action")?;
        let internal = replayable(run.event_origin(), &rule, &run.event_name, &action, &fields);
        let rule = &rule;
        let fields = &fields;
        mq.enqueue_or_verify_with(msg, move |tx| {
            let actual = MessageQueue::message_by_id(&tx, &msg.id, None)?.ok_or("queue row missing")?;
            let mut expected = (*msg).clone();
            expected.payload = duduclaw_security::credential_detect::mask(&msg.payload);
            if material_hash(&actual) != material_hash(&expected) {
                return Err("queue material changed".into());
            }
            if protected {
                let receipt = fence.approval_queue_receipt(&actual.id)?.ok_or("queue receipt missing")?;
                if !receipt.enqueue_in_progress() || receipt.claimed || receipt.run.run_id != run.run_id
                    || !receipt.matches_message(&actual) || !run_event_identity_matches(run, fields)
                {
                    return Err("queue receipt changed".into());
                }
            }
            let commit = || {
                // This transaction is already staged. Every refusal drops it.
                self.check_step_pause(step, fields, rule, run).map_err(|(_, detail)| detail)?;
                crate::entry_gate::check_task_assignee(home, &msg.target)
                    .map_err(|_| "queue recipient unavailable")?;
                if crate::autopilot_scope::check(home, rule, Some(step), fields, run.event_origin())
                    != crate::autopilot_scope::ScopeDecision::Allow
                {
                    return Err("queue scope withdrawn".into());
                }
                // A normal RM-138 tail already carries the account/edition proof.
                // A resumed delegation must also prove current recipient access.
                if internal && !protected && (proof.is_none() || run.detail.as_deref() == Some("autonomy_paused")) {
                    Self::check_task_queue_access(home, rule, fields, &msg.target)?;
                }
                #[cfg(test)]
                if let Some(hook) = self.before_queue_commit_hook.lock().unwrap().take() { hook(); }
                // Production uses wall time after waiting for every lock.
                // Unit fixtures drive the executor with an injected UTC clock.
                #[cfg(not(test))]
                let now = now.max(Utc::now());
                let due = run.next_at.as_deref().or_else(||
                    (internal && run.step_index == 0).then_some(run.created_at.as_str()));
                if let Some(due) = due {
                    let due = DateTime::parse_from_rfc3339(due).map_err(|_| "invalid queue deadline")?.with_timezone(&Utc);
                    if now < due || now.signed_duration_since(due) > ChronoDuration::minutes(60) {
                        return Err("queue outside original deadline".into());
                    }
                }
                if !duduclaw_core::gateway_instance::held(home)
                    || !matches!(rule_window_decision(home, rule, now), WindowDecision::Inside)
                    || !fence.running_queue_step(run, lease_owner(), now, sealed_id)?
                {
                    return Err("queue lease or window changed".into());
                }
                tx.commit().map_err(|e| format!("commit automation queue: {e}"))
            };
            let authorize = || {
                if let Some(proof) = proof { return proof.publish(commit); }
                if protected || (internal && crate::autopilot_approval::task_owner(rule).is_some()) {
                    // Read-only scope helpers open their own snapshots. Reserve
                    // the existing ACL writer until queue commit; never create
                    // or migrate an identity database in this lock order.
                    let mut db = rusqlite::Connection::open_with_flags(home.join("users.db"),
                        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE).map_err(|e| e.to_string())?;
                    db.busy_timeout(std::time::Duration::from_millis(250)).map_err(|e| e.to_string())?;
                    let _acl = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                        .map_err(|e| e.to_string())?;
                    return commit();
                }
                commit()
            };
            if crate::approval::lifecycle::is_trigger(&run.event_name) {
                crate::approval::lifecycle::with_dispatch_authority(home, &run.event_name, fields, authorize)?
                    .ok_or_else(|| "approval source withdrawn".to_string())
            } else { authorize() }
        }).await.map(|_| ())
    }

    fn check_task_queue_access(
        home: &std::path::Path, rule: &AutopilotRuleRow, fields: &serde_json::Map<String, Value>, target: &str,
    ) -> Result<(), String> {
        use duduclaw_auth::AccessLevel;
        let db = crate::decision_notify::open_user_db_read_only(home)?;
        let Some(owner) = crate::autopilot_approval::task_owner(rule) else {
            if db.is_none() && rule.owner_department.is_none()
                && rule.created_by_user_id.is_none() && rule.updated_by_user_id.is_none() { return Ok(()); }
            return Err("queue editor unavailable".into());
        };
        let db = db.ok_or("queue editor store unavailable")?;
        let reader = db.live_user_context(owner)?.ok_or("queue editor unavailable")?;
        if reader.must_change_password || !reader.has_agent_access(target, AccessLevel::Operator)
            || (!reader.is_admin() && crate::machine_employee::requires_admin_for_id(home, target))
        {
            return Err("queue assignment revoked".into());
        }
        if !reader.is_admin() && let Some(department) = rule.owner_department.as_deref()
            && (reader.role != duduclaw_auth::UserRole::Manager
                || !db.dept_grants_for_user(owner)?.iter().any(|(name, groups)|
                    name == department && groups.contains(&crate::dept_grants::GrantGroup::Automation)))
        {
            return Err("queue department access revoked".into());
        }
        if let Some(source) = fields.get("task").and_then(|task| task.get("assigned_to"))
            .and_then(Value::as_str).filter(|id| !id.is_empty())
            && !reader.has_agent_access(source, AccessLevel::Viewer)
        {
            return Err("queue source revoked".into());
        }
        Ok(())
    }

    pub(super) async fn start_run(
        &self, origin: EventOrigin, rule: &AutopilotRuleRow, event_name: &str,
        fields: &serde_json::Map<String, Value>, now: DateTime<Utc>,
    ) -> Result<(), String> {
        self.start_run_delivery(origin, rule, event_name, fields, now, None).await
    }

    pub(super) async fn start_run_delivery(
        &self, origin: EventOrigin, rule: &AutopilotRuleRow, event_name: &str,
        fields: &serde_json::Map<String, Value>, now: DateTime<Utc>, delivery: Option<DurableDelivery<'_>>,
    ) -> Result<(), String> {
        if !self.admit_rule_or_retry(origin, rule, fields, now).await? { return Ok(()); }
        let actions = match steps_action(rule) {
            Ok(actions) => actions,
            Err(detail) => {
                return self.store.append_step_history(&AutopilotHistoryRow {
                    id: uuid::Uuid::new_v4().to_string(), rule_id: rule.id.clone(),
                    rule_name: rule.name.clone(), triggered_at: run_ts(now),
                    result: "invalid_action".into(), details: Some(detail),
                }).await;
            }
        };
        let run_id = delivery.map_or_else(|| uuid::Uuid::new_v4().to_string(),
            |delivery| delivery.run_id(&rule.id));
        let rule_hash = rule_revision_hash(rule);
        let run = AutopilotRunRow {
            dedupe_key: delivery.map_or_else(
                || run_dedupe_key(&rule.id, &rule_hash, event_name, fields),
                |_| run_id.clone()),
            event_ref: event_ref(event_name, fields), run_id: run_id.clone(),
            rule_id: rule.id.clone(), rule_name: rule.name.clone(), rule_hash,
            event_name: event_name.into(), fields_json: serde_json::to_string(fields).map_err(|e| e.to_string())?,
            state: RUN_PENDING.into(), step_index: 0, step_count: actions.len() as i64,
            next_at: None, lease_owner: None, lease_until: None,
            gateway_origin: origin.is_gateway(), owner_department: rule.owner_department.clone(), outcome: None, detail: None,
            created_at: run_ts(now), updated_at: run_ts(now),
            notice_pending: false, notice_push_state: None, notice_push_attempts: 0, notice_push_next_at: None,
        };
        if actions.iter().any(|s| s["type"] == "draft_mail") {
            duduclaw_core::authority_coordinator::AuthorityCoordinator::new(&self.home_dir)
                .initialize().map_err(|_| "mail authority unavailable")?;
        }
        let steps: Vec<_> = actions.iter().enumerate().map(|(i, action)| Ok(AutopilotRunStepRow {
            run_id: run_id.clone(), step_index: i as i64,
            step_type: action["type"].as_str().unwrap_or_default().into(), state: STEP_PENDING.into(),
            idempotency_key: step_idempotency_key(&run_id, i as i64), dispatch_id: None,
            queue_message_id: None, started_at: None, finished_at: None,
            detail: if action["type"] == "draft_mail" {
                Some(draft_mail::identity(&self.home_dir, action)?)
            } else if action["type"] == "delegate" {
                // Consume this provenance atomically on the first start.
                // A legacy NULL start is insufficient to prove no execution.
                Some("delegate_unstarted_v1".into())
            } else if action["type"] == "create_task" {
                crate::autopilot_approval::task_owner(rule).map(str::to_owned)
            } else { None },
        })).collect::<Result<Vec<_>, String>>()?;
        let mut circuit_update = None;
        let outcome = if delivery.is_some_and(DurableDelivery::is_protected) {
            self.store.insert_run_with_admission(&run, &steps, now, || {
                // The transaction has already checked duplicate and capacity.
                // Try-lock under the writer fence to avoid inverting locks.
                let guard = self.circuit.try_lock().map_err(|_| "approval circuit state busy")?;
                let mut next = guard.get(&rule.id).cloned().unwrap_or_else(CircuitState::new_closed);
                let (allowed, transition) = next.admit(Instant::now());
                circuit_update = Some((guard, next, transition));
                Ok(allowed)
            }).await?
        } else {
            self.store.insert_run(&run, &steps, now).await?
        };
        // No in-memory count takes effect if the writer transaction rolled back.
        if let Some((mut guard, next, transition)) = circuit_update {
            guard.insert(rule.id.clone(), next);
            drop(guard);
            if let Some(transition) = transition {
                self.record_circuit_transition(rule, now, transition, false).await;
            }
        }
        match outcome {
            RunInsertOutcome::Inserted => {
                // The only fire-counter increment for an admitted steps run.
                self.store.append_history(&AutopilotHistoryRow {
                    id: format!("run:{run_id}:started"), rule_id: rule.id.clone(), rule_name: rule.name.clone(),
                    triggered_at: run_ts(now), result: "run_started".into(),
                    details: Some(format!("run {run_id}: {} steps ({event_name})", steps.len())),
                }).await?;
                if delivery.is_none() && duduclaw_core::gateway_instance::held(&self.home_dir)
                    && self.store.claim_run(&run_id, lease_owner(), now).await?
                {
                    self.advance_run(&run_id, now).await?;
                }
            }
            RunInsertOutcome::Duplicate => debug!(%run_id, "autopilot: duplicate event run ignored"),
            RunInsertOutcome::CircuitDeferred => return Err("approval admission deferred by circuit breaker".into()),
            outcome => {
                // Backpressure keeps the outbox row; the next attempt reuses
                // each accepted rule's key even after a partial batch/crash.
                if matches!(delivery, Some(DurableDelivery::Drive(_))) {
                    return Err(format!("Drive run admission deferred: {outcome:?}"));
                }
                if delivery.is_some_and(DurableDelivery::is_protected)
                    && matches!(outcome, RunInsertOutcome::RuleLimit | RunInsertOutcome::GlobalLimit)
                {
                    return Err("approval rule admission deferred by run capacity".into());
                }
                let result = match outcome {
                    RunInsertOutcome::RuleLimit | RunInsertOutcome::GlobalLimit => "run_limit",
                    RunInsertOutcome::FieldsTooLarge => "fields_too_large",
                    RunInsertOutcome::Inserted | RunInsertOutcome::Duplicate | RunInsertOutcome::CircuitDeferred => unreachable!(),
                };
                self.store.append_step_history(&AutopilotHistoryRow {
                    id: format!("run:{run_id}:rejected"), rule_id: rule.id.clone(), rule_name: rule.name.clone(),
                    triggered_at: run_ts(now), result: result.into(), details: Some(format!("{outcome:?}")),
                }).await?;
            }
        }
        Ok(())
    }

    pub(super) async fn advance_assignment_once(&self)->Result<(),String>{
        if !duduclaw_core::gateway_instance::held(&self.home_dir) {return Ok(());}
        let now=Utc::now();
        if let Some(id)=self.store.assignment_candidates(now,true).await?.first() {
            return self.recover_run(id,now).await;
        }
        if let Some(id)=self.store.assignment_candidates(now,false).await?.first()
            && self.store.claim_run(id,lease_owner(),now).await? {
            self.advance_run(id,now).await?;
        }
        Ok(())
    }

    pub(crate) async fn resume_runs_once(&self, now: DateTime<Utc>) -> Result<(), String> {
        // Defense in depth for callers outside the main resume tick.
        if !duduclaw_core::gateway_instance::held(&self.home_dir) {
            return Ok(());
        }
        if let Some(queue) = &self.message_queue {
            self.store.recover_previous_approval_handoffs(queue, now).await?;
        }
        self.reconcile_approval_runs_once(now).await?;
        self.announce_run_notices_once(now).await?;
        for run in self.store.list_unsupported_runs(50).await? {
            if self.store.settle_unclaimed_run(&run.run_id, &[&run.state], "unsupported_state", None, now).await? {
                self.announce_run_notices_once(now).await?;
            }
        }
        for id in self.store.list_expired_running_runs(now, 50).await? {
            if let Err(error) = self.recover_run(&id, now).await {
                warn!(run_id = %id, %error, "autopilot: run recovery failed");
            }
        }
        // Give ordinary work its own batch even if every deferred employee
        // remains paused. Retry in oldest-check order without moving next_at.
        let mut due = self.store.list_due_runs(now, 50).await?;
        due.extend(self.store.list_paused_runs(now, 20).await?);
        for id in due {
            match self.store.claim_run(&id, lease_owner(), now).await {
                Ok(true) => {
                    if let Err(error) = self.advance_run(&id, now).await {
                        warn!(run_id = %id, %error, "autopilot: run advancement failed");
                    }
                }
                Ok(false) => {}
                Err(error) => warn!(run_id = %id, %error, "autopilot: run claim failed"),
            }
        }
        Ok(())
    }

    /// Durable bridge from the approval ledger to the run state machine.
    /// A crash after dispatch settlement is repaired by the next lock-holder tick.
    pub(super) async fn reconcile_approval_runs_once(&self, now: DateTime<Utc>) -> Result<(), String> {
        use crate::autopilot_approval as gate;
        use crate::autopilot_store::{DISPATCH_AWAITING, DISPATCH_EXECUTING, DISPATCH_REQUESTING, DISPATCH_SETTLED};
        if !duduclaw_core::gateway_instance::held(&self.home_dir) { return Ok(()); }
        for run in self.store.list_awaiting_approval_runs().await? {
            let steps = self.store.list_run_steps(&run.run_id).await?;
            let step = steps.iter().find(|step| step.step_index == run.step_index);
            let dispatch = match step.and_then(|step| step.dispatch_id.as_deref()) {
                Some(id) => self.store.get_dispatch(id).await?,
                None => None,
            };
            let valid = dispatch.as_ref().filter(|row| {
                row.run_id.as_deref() == Some(run.run_id.as_str()) && row.step_index == Some(run.step_index)
                    && row.rule_id == run.rule_id && row.rule_hash == run.rule_hash
                    && step.is_some_and(|step| step.state == STEP_RUNNING)
            });
            let (outcome, detail) = match valid {
                Some(row) if row.state == DISPATCH_SETTLED => {
                    let detail = row.detail.as_deref();
                    let outcome = match row.outcome.as_deref() {
                        Some(gate::RESULT_SUCCESS) if step.is_some_and(|s| s.step_type == "draft_mail") => {
                            if draft_mail::settled_matches(row, step.and_then(|s| s.detail.as_deref())) {
                                "completed"
                            } else { "execution_uncertain" }
                        }
                        Some(gate::RESULT_SUCCESS) => "completed",
                        Some(gate::RESULT_DENIED) => "denied",
                        Some(gate::RESULT_EXPIRED) => "expired",
                        Some(gate::RESULT_STALE) => "stale_rule_changed",
                        Some(gate::RESULT_BREAKER_OPEN) => "blocked_breaker_open",
                        Some(gate::RESULT_SKIPPED) if matches!(detail, Some("scope_denied" | DEPARTMENT_CONTAINMENT_SKIP)) => "scope_denied",
                        Some(gate::RESULT_SKIPPED) => "autonomy_paused",
                        Some(gate::RESULT_FAILURE) => "step_failed",
                        Some(gate::RESULT_UNCERTAIN) => "execution_uncertain",
                        _ => "approval_error",
                    };
                    (outcome, detail)
                }
                Some(row) if matches!(row.state.as_str(), DISPATCH_REQUESTING | DISPATCH_AWAITING | DISPATCH_EXECUTING) => continue,
                _ => ("approval_error", Some("核准紀錄不存在或與流程步驟不符")),
            };
            if run.event_name==crate::odoo_events::assignee::TRIGGER && outcome=="completed" {
                self.store.resume_approved_assignment(&run).await?;
                continue;
            }
            // Stable ID makes re-driving a crash between this audit and the
            // run CAS harmless; neither write increments trigger_count.
            self.store.append_step_history(&AutopilotHistoryRow {
                id: format!("run:{}:step:{}", run.run_id, run.step_index),
                rule_id: run.rule_id.clone(), rule_name: run.rule_name.clone(), triggered_at: run_ts(now),
                result: if outcome == "completed" { "step_done" } else { "step_failed" }.into(),
                details: detail.map(str::to_owned),
            }).await?;
            if outcome == "completed" {
                let row = valid.expect("success requires a bound dispatch");
                self.store.resume_after_approval(&run.run_id, run.step_index, &row.dispatch_id, now).await?;
            } else {
                self.store.settle_unclaimed_run(&run.run_id, &[RUN_AWAITING_APPROVAL], outcome, detail, now).await?;
            }
        }
        self.announce_run_notices_once(now).await
    }

    async fn recover_run(&self, id: &str, now: DateTime<Utc>) -> Result<(), String> {
        if !self.store.reclaim_expired_run(id, lease_owner(), now).await? {
            return Ok(());
        }
        let run = self.store.get_run(id).await?.ok_or("reclaimed run missing")?;
        if let Some(dispatch) = self.store.get_step_dispatch(id, run.step_index).await? {
            if dispatch.state == crate::autopilot_store::DISPATCH_SETTLED
                && dispatch.outcome.as_deref() == Some(crate::autopilot_approval::RESULT_APPROVAL_ERROR)
            {
                // Filing recovery could not bind this run. Once its lease is
                // reclaimable, settle it without rendering or filing again.
                if self.finish_run_step(&run, STEP_FAILED, dispatch.detail.as_deref(), None,
                    RunNext::Settle { outcome: "approval_error".into(), detail: dispatch.detail.clone() }, now)
                    .await?
                {
                    return Ok(());
                }
                // A missing/non-running step can itself make binding impossible.
                return self.settle_run(&run, "approval_error", dispatch.detail.as_deref(), now).await;
            }
        }
        let steps = self.store.list_run_steps(id).await?;
        if let Some(step) = steps.iter().find(|s| s.step_index == run.step_index) {
            // Old versions could clear started_at while leaving the run
            // leased. A crash in that window is indistinguishable from a
            // pre-start crash. Do not grant either case fresh execution.
            if step.state == STEP_PENDING && step.step_type == "delegate"
                && step.detail.as_deref() != Some("delegate_unstarted_v1")
            {
                return self.settle_run(&run, "execution_uncertain", None, now).await;
            }
            if step.state == STEP_RUNNING && step.step_type == "webhook" {
                self.record_webhook(&run, Delivery::Unknown(None), now).await?;
                return Ok(());
            }
            // Only the gateway lock holder reclaims a crashed writer. Resolve
            // committed effects before live rule, scope, time or ACL checks.
            if step.state == STEP_RUNNING && step.step_type == "create_task" {
                let intent = step.detail.as_deref()
                    .and_then(|value| serde_json::from_str::<crate::task_store::TaskIntent>(value).ok());
                let Some(intent) = intent.filter(|_| steps.len() as i64 == run.step_count
                    && step.idempotency_key == step_idempotency_key(id, run.step_index)) else {
                    return self.settle_run(&run, "invalid_state", Some("missing task binding"), now).await;
                };
                if !intent.gated {
                    if step.dispatch_id.is_some() {
                        return self.settle_run(&run, "invalid_state", Some("unexpected task approval"), now).await;
                    }
                    if let Some(receipt) = self.task_store.autopilot_task_receipt(id, run.step_index).await? {
                        if receipt.intent_sha256 != intent.digest(&run) {
                            return self.settle_run(&run, "invalid_state", Some("task receipt mismatch"), now).await;
                        }
                        let detail = receipt.detail();
                        self.finish_run_step(&run, STEP_DONE, Some(&detail), None, Self::next_run_step(&run), now).await?;
                        return Ok(());
                    }
                }
            }
            if step.state == STEP_RUNNING
                && matches!(step.step_type.as_str(), "notify" | "proactive_notify")
            {
                let gated = self.store.get_rule(&run.rule_id).await?
                    .and_then(|rule| steps_action(&rule).ok())
                    .and_then(|steps| usize::try_from(run.step_index).ok().and_then(|i| steps.get(i).cloned()))
                    .is_some_and(|step| crate::approval::rule_requires_approval(&step));
                if !gated {
                    return self.settle_run(&run, "execution_uncertain", None, now).await;
                }
            }
        }
        // Pending steps advance normally. Running queue actions are reconciled
        // in advance_run, after checking the rule and exact rendered delivery.
        self.advance_run(id, now).await
    }

    fn check_step_pause(
        &self, step: &Value, fields: &serde_json::Map<String, Value>,
        rule: &AutopilotRuleRow, run: &AutopilotRunRow,
    ) -> Result<(), (String, String)> {
        let denial = |pause: Box<duduclaw_core::autonomy_gate::PauseInfo>| {
            let code = if pause.entry.is_some() && pause.state_error.is_none() {
                "operator_pause"
            } else { "autonomy_paused" };
            (code.to_owned(), format!("autonomy paused: {pause}"))
        };
        self.autonomy_gate(step, fields).map_err(denial)?;
        if run.event_name == crate::autopilot_store::delivery_failures::TRIGGER {
            // Resolve the source from the private receipt instead of exposing
            // an employee identifier in the rule's event projection.
            let (_, source) = crate::autopilot_store::delivery_failures::current_owner(&self.home_dir, fields)
                .ok().flatten().ok_or_else(|| ("scope_denied".to_owned(), "delivery source unavailable".to_owned()))?;
            use duduclaw_core::autonomy_gate::{self, AutonomyPath};
            autonomy_gate::check(&self.home_dir, &source, AutonomyPath::Autopilot).map_err(denial)?;
        }
        if matches!(rule.trigger_event.as_str(), "task_created" | "task_updated" | "task_status_changed")
            && run.gateway_origin
            && let Some(source) = fields.get("task").and_then(|task| task.get("assigned_to")).and_then(Value::as_str)
            && !source.is_empty()
            && serde_json::from_str::<Value>(&rule.action).is_ok_and(|action|
                replayable(run.event_origin(), rule, &run.event_name, &action, fields))
        {
            use duduclaw_core::autonomy_gate::{self, AutonomyPath};
            if !duduclaw_core::is_valid_agent_id(source) {
                return Err(("scope_denied".into(), "invalid task source".into()));
            }
            autonomy_gate::check(&self.home_dir, source, AutonomyPath::Autopilot).map_err(denial)?;
        }
        Ok(())
    }

    async fn handle_step_denial(
        &self, run: &AutopilotRunRow, may_defer: bool, (code, detail): (String, String), now: DateTime<Utc>,
    ) -> Result<(), String> {
        if code == "operator_pause" {
            if may_defer {
                if self.store.defer_paused_step(run, lease_owner(), now).await? { return Ok(()); }
                return self.settle_run(run, "execution_uncertain", None, now).await;
            }
            return self.settle_run(run, "autonomy_paused", Some(&detail), now).await;
        }
        self.settle_run(run, &code, Some(&detail), now).await
    }

    /// Preparation must precede this fence: prepare_run_skill reads the store.
    /// Only the fence's own connection may write the point of no return here.
    pub(super) async fn checked_run_step(
        &self, run: &AutopilotRunRow, fields: &serde_json::Map<String, Value>, now: DateTime<Utc>,
        wait_deadline: Option<DateTime<Utc>>, reconcile_only: bool, task_binding: Option<&str>,
        approval_message: Option<(&str, &Projection, bool)>,
        source: &AutopilotRuleRow, actions: &[Value], gated: bool, retry_queue: bool,
    ) -> Result<Result<(bool, Option<TaskAuthority>), (String, String)>, String> {
        // Acquire only after rendering and queue recovery, never under a
        // SQLite writer. Existing exact queue deliveries need no new grant.
        let authority = if !gated && reconcile_only && task_binding.is_none() {
            None
        } else {
            let mail = usize::try_from(run.step_index).ok().and_then(|i| actions.get(i))
                .is_some_and(|step| step["type"] == "draft_mail");
            match self.task_authority(source, actions, run.step_index, !gated || mail).await {
                Ok(proof) => proof,
                Err(task_action::AccessFailure::Retry(error)) => return Err(error),
                Err(task_action::AccessFailure::Denied(reason)) => {
                    // A pause may have landed during the task authority read.
                    // Only an independently verified pause can defer this step.
                    if !gated && !reconcile_only && task_binding.is_some()
                        && serde_json::from_str::<Value>(&source.action).is_ok_and(|action|
                            replayable(run.event_origin(), source, &run.event_name, &action, fields))
                        && let Some(step) = usize::try_from(run.step_index).ok().and_then(|i| actions.get(i))
                        && let Err(denial) = self.check_step_pause(step, fields, source, run)
                    {
                        return Ok(Err(denial));
                    }
                    let outcome = if task_binding.is_some() && !gated { "step_failed" } else { "scope_denied" };
                    return Ok(Err((outcome.into(), reason)));
                }
            }
        };
        if run.event_name == crate::odoo_events::assignee::TRIGGER {
            if let Err(reason) = crate::odoo_events::assignee::recheck(&self.home_dir, fields, source).await {
                if matches!(reason, "odoo_read_retry" | "odoo_assignment_storage_unavailable") {
                    return Err(reason.into());
                }
                return Ok(Err(("scope_denied".into(), reason.into())));
            }
        }
        // Scope checks can read other stores. For protected transitions
        // prepare from a snapshot and revalidate it under with_rule below.
        let (fence, rule) = if authority.is_some() {
            (None, self.store.get_rule(&run.rule_id).await?)
        } else {
            let (fence, rule) = self.store.fence_rule(&run.rule_id).await?;
            (Some(fence), rule)
        };
        let checked: Result<(), (String, String)> = async {
            let rule = rule.ok_or_else(|| ("rule_removed".into(), "規則已刪除".into()))?;
            if !rule.enabled {
                return Err(("rule_disabled".into(), "規則已停用".into()));
            }
            if rule_revision_hash(&rule) != run.rule_hash || rule.owner_department != run.owner_department {
                return Err(("stale_rule_changed".into(), "規則在等待期間被修改，後續步驟已取消".into()));
            }
            if self.breaker_blocks_execution(&run.rule_id).await {
                return Err(("blocked_breaker_open".into(), "規則斷路器已開啟".into()));
            }
            let steps = steps_action(&rule).map_err(|e| ("invalid_action".into(), e))?;
            if run.step_count != steps.len() as i64 {
                return Err(("invalid_action".into(), "stored step count mismatch".into()));
            }
            let mut step = usize::try_from(run.step_index).ok().and_then(|i| steps.get(i)).cloned()
                .ok_or_else(|| ("invalid_action".into(), "stored step index invalid".into()))?;
            crate::odoo_events::assignee::bind(&rule, fields, &mut step)
                .map_err(|e| ("scope_denied".into(), e))?;
            self.check_step_pause(&step, fields, &rule, run)?;
            match rule_window_decision(&self.home_dir, &rule, now) {
                WindowDecision::Inside => {}
                WindowDecision::Outside { detail } => return Err(("outside_window".into(), detail)),
                WindowDecision::ZoneUnresolved { detail } => return Err(("outside_window_tz_unresolved".into(), detail)),
                WindowDecision::Invalid { detail } => return Err(("active_window_invalid".into(), detail)),
            }
            if let crate::autopilot_scope::ScopeDecision::Deny { .. } =
                crate::autopilot_scope::check(&self.home_dir, &rule, Some(&step), fields, run.event_origin())
            {
                return Err(("scope_denied".into(), DEPARTMENT_CONTAINMENT_SKIP.into()));
            }
            Ok(())
        }.await;
        if let Err(denied) = checked {
            // Roll back and release the mutex before the caller settles the run.
            drop(fence);
            return Ok(Err(denied));
        }
        let webhook_action = usize::try_from(run.step_index).ok().and_then(|index| actions.get(index))
            .filter(|step| step["type"] == "webhook");
        let webhook = webhook_action.is_some();
        let _webhook_admission = if let Some(action) = webhook_action {
            if authority.is_none() {
                return Ok(Err(("scope_denied".into(), "webhook authority missing".into())));
            }
            match self.webhook_admission(action, fields).await {
                Ok(lease) => Some(lease),
                Err(pause) => {
                    let code = if pause.entry.is_some() && pause.state_error.is_none() {
                        "operator_pause"
                    } else {
                        "autonomy_paused"
                    };
                    return Ok(Err((code.into(), format!("autonomy paused: {pause}"))));
                }
            }
        } else {
            None
        };
        let transition = |fence: &crate::autopilot_store::RuleFence<'_>|
            -> Result<Result<bool, (String, String)>, String> {
            // Only a fresh, authorized pending step can own this one-shot request.
            if webhook && (retry_queue || reconcile_only || gated || task_binding.is_some()
                || approval_message.is_some() || wait_deadline.is_some() || !fence.matches_webhook_input(run)?)
            {
                return Ok(Err(("invalid_state".into(), "webhook input changed".into())));
            }
            let now = if webhook { Utc::now() } else { now };
            let changed = if let Some((message_id, projection, recovering)) = approval_message {
                if !fence.seal_approval_message(run, lease_owner(), now, message_id, projection, recovering)? {
                    return Ok(Err(("queue_receipt_changed".into(), "核准事件的佇列憑據已失效".into())));
                }
                true
            } else if retry_queue {
                fence.running_queue_step(run, lease_owner(), now, None)?
            } else if let Some(next_at) = wait_deadline {
                fence.complete_wait_step(&run.run_id, run.step_index, lease_owner(), next_at, now)?
            } else if reconcile_only {
                match task_binding {
                    Some(binding) if usize::try_from(run.step_index).ok().and_then(|i| actions.get(i))
                        .is_some_and(|step| step["type"] == "draft_mail") =>
                            fence.matches_intent(run, binding, "draft_mail")?,
                    Some(binding) => fence.matches_task_intent(run, binding)?,
                    None => true,
                }
            } else {
                fence.mark_step_running(&run.run_id, run.step_index, lease_owner(), now)?
            };
            if changed && !reconcile_only && let Some(binding) = task_binding {
                fence.pin_task_intent(run, binding)?;
            }
            Ok(Ok(changed))
        };
        let changed = if let Some(proof) = &authority {
            proof.with_rule(&self.store, &run.rule_id, |fence, current| {
                if !current.enabled || rule_revision_hash(&current) != run.rule_hash
                    || current.owner_department != run.owner_department
                    || (webhook && !webhook_rule_current(run, &current))
                {
                    return Ok(Err(("stale_rule_changed".into(), "rule changed before step".into())));
                }
                transition(fence)
            })?
        } else {
            let fence = fence.ok_or("missing step reservation")?;
            let changed = transition(&fence)?;
            if changed.is_ok() { fence.release()?; }
            changed
        };
        Ok(changed.map(|changed| (changed, authority)))
    }

    async fn advance_run(&self, id: &str, now: DateTime<Utc>) -> Result<(), String> {
        // Valid envelopes contain at most five steps; malformed persistence must
        // never turn this into an unbounded loop.
        for _ in 0..5 {
            if !duduclaw_core::gateway_instance::held(&self.home_dir) {
                return Ok(());
            }
            let run = self.store.get_run(id).await?.ok_or("claimed run missing")?;
            if run.state != RUN_RUNNING || run.lease_owner.as_deref() != Some(lease_owner()) {
                return Ok(());
            }
            let fields: serde_json::Map<String, Value> = match serde_json::from_str(&run.fields_json) {
                Ok(fields) => fields,
                Err(_) => return self.settle_run(&run, "fields_unreadable", None, now).await,
            };
            let rule = match self.store.get_rule(&run.rule_id).await? {
                Some(rule) => rule,
                None => return self.settle_run(&run, "rule_removed", None, now).await,
            };
            if !rule.enabled {
                return self.settle_run(&run, "rule_disabled", None, now).await;
            }
            if rule_revision_hash(&rule) != run.rule_hash || rule.owner_department != run.owner_department {
                return self.settle_run(&run, "stale_rule_changed", None, now).await;
            }
            let mut actions = match steps_action(&rule) {
                Ok(actions) if actions.len() as i64 == run.step_count => actions,
                _ => return self.settle_run(&run, "invalid_action", None, now).await,
            };
            if (rule.trigger_event == crate::odoo_events::assignee::TRIGGER || run.event_name == crate::odoo_events::assignee::TRIGGER)
                && (rule.trigger_event != run.event_name || actions.iter_mut().any(|step|
                crate::odoo_events::assignee::bind(&rule, &fields, step).is_err())) {
                return self.settle_run(&run, "scope_denied", None, now).await;
            }
            let action = match usize::try_from(run.step_index).ok().and_then(|i| actions.get(i)) {
                Some(action) => action,
                None => return self.settle_run(&run, "invalid_action", None, now).await,
            };
            if let crate::autopilot_scope::ScopeDecision::Deny { .. } =
                crate::autopilot_scope::check(&self.home_dir, &rule, Some(action), &fields, run.event_origin())
            {
                return self.settle_run(&run, "scope_denied", Some(DEPARTMENT_CONTAINMENT_SKIP), now).await;
            }
            let rows = self.store.list_run_steps(id).await?;
            let Some(step) = rows.iter().find(|s| s.step_index == run.step_index) else {
                return self.settle_run(&run, "invalid_state", Some("step missing"), now).await;
            };
            if rows.len() as i64 != run.step_count
                || step.step_type != action["type"].as_str().unwrap_or_default()
                || step.idempotency_key != step_idempotency_key(id, run.step_index)
            {
                return self.settle_run(&run, "invalid_state", Some("step identity mismatch"), now).await;
            }
            // An interrupted legacy wait uses its own started_at deadline,
            // not the wake-up timestamp left by an earlier wait.
            if !(step.state == STEP_RUNNING && step.step_type == "wait") {
                if let Some(next_at) = &run.next_at {
                    match DateTime::parse_from_rfc3339(next_at) {
                        Ok(due) if now.signed_duration_since(due.with_timezone(&Utc)) > ChronoDuration::minutes(60) => {
                            return self.settle_run(&run, "missed_late", None, now).await;
                        }
                        Ok(_) => {}
                        Err(_) => return self.settle_run(&run, "invalid_state", Some("invalid next_at"), now).await,
                    }
                }
            }
            let mut gated = crate::approval::rule_requires_approval(action);
            let queue_action = matches!(step.step_type.as_str(), "delegate" | "run_skill");
            let mail_action = step.step_type == "draft_mail";
            if mail_action && !gated {
                return self.settle_run(&run, "invalid_action", Some("mail approval required"), now).await;
            }
            let task_action = step.step_type == "create_task";
            let retry_task = task_action && step.state == STEP_RUNNING;
            if task_action && step.state == STEP_PENDING
                && step.detail.as_deref() != crate::autopilot_approval::task_owner(&rule)
            {
                return self.settle_run(&run, "stale_rule_changed", None, now).await;
            }
            let may_defer = step.state == STEP_PENDING && !gated
                && (step.step_type != "delegate" || step.detail.as_deref() == Some("delegate_unstarted_v1"))
                && serde_json::from_str::<Value>(&rule.action).is_ok_and(|action|
                    replayable(run.event_origin(), &rule, &run.event_name, &action, &fields))
                && run_event_identity_matches(&run, &fields);
            if run.detail.as_deref() == Some("autonomy_paused") && step.state == STEP_PENDING
                && (!may_defer || run.next_at.is_none() || step.started_at.is_some()
                    || step.finished_at.is_some() || step.queue_message_id.is_some() || step.dispatch_id.is_some())
            {
                return self.settle_run(&run, "execution_uncertain", None, now).await;
            }
            if step.step_type == "webhook" {
                if step.state == STEP_RUNNING {
                    self.record_webhook(&run, Delivery::Unknown(None), now).await?;
                    return Ok(());
                }
                if step.state != STEP_PENDING || step.dispatch_id.is_some() || step.queue_message_id.is_some() {
                    return self.settle_run(&run, "invalid_state", None, now).await;
                }
                // Return to the durable scheduler for any following step.
                return self.deliver_webhook(&run, &rule, &actions, action, &fields).await;
            }
            // A crash between admission and the first claim must not refresh
            // the first step's one-hour lateness budget.
            if may_defer && run.step_index == 0 && run.next_at.is_none()
                && !DateTime::parse_from_rfc3339(&run.created_at).is_ok_and(|created|
                    now.signed_duration_since(created.with_timezone(&Utc)) <= ChronoDuration::minutes(60))
            {
                return self.settle_run(&run, "missed_late", None, now).await;
            }
            // Check before rendering or taking a task grant, and again under
            // the rule fence. Never turn a running recovery into a new retry.
            if may_defer && let Err(denial) = self.check_step_pause(action, &fields, &rule, &run) {
                return self.handle_step_denial(&run, true, denial, now).await;
            }
            let message_id = if crate::autopilot_scope::is_protected_trigger(&run.event_name) {
                format!("{}{}:{}", crate::autopilot_scope::APPROVAL_QUEUE_PREFIX, id, run.step_index)
            } else {
                queue_id(id, run.step_index)
            };
            let wait_deadline = if step.step_type == "wait" {
                let minutes = action["minutes"].as_i64().filter(|n| (1..=1440).contains(n))
                    .ok_or("invalid wait minutes")?;
                let started = if step.state == STEP_RUNNING {
                    match step.started_at.as_deref().and_then(|s| DateTime::parse_from_rfc3339(s).ok()) {
                        Some(started) => started.with_timezone(&Utc),
                        None => return self.settle_run(&run, "invalid_state", Some("invalid wait started_at"), now).await,
                    }
                } else { now };
                let deadline = started.checked_add_signed(ChronoDuration::minutes(minutes)).ok_or("wait timestamp overflow")?;
                if now.signed_duration_since(deadline) > ChronoDuration::minutes(60) {
                    return self.settle_run(&run, "missed_late", None, now).await;
                }
                Some(deadline)
            } else { None };
            let perception = sanitize_perception_fields(&fields, &self.home_dir);
            let projection=(run.event_name==crate::odoo_events::assignee::TRIGGER)
                .then(||crate::odoo_events::assignee::public_fields(&fields));
            let effective = projection.as_ref().or_else(||perception.as_ref().map(|(f, _)| f)).unwrap_or(&fields);
            let banner = perception.as_ref().and_then(|(_, b)| b.as_deref());
            let prepared = if wait_deadline.is_some() {
                Ok(None)
            } else if mail_action {
                draft_mail::prepare(&self.home_dir, &rule, &run, action, effective, banner).map(Some)
            } else if task_action {
                task_action::prepare_task_action(&rule, action, effective, banner).map(Some)
            } else {
                self.prepare_action(&rule.id, &rule.name, action, &fields, effective, banner).await
            };
            if gated && run.event_name==crate::odoo_events::assignee::TRIGGER && step.dispatch_id.is_some() {
                use crate::autopilot_approval as gate;
                let row=self.store.get_step_dispatch(id,run.step_index).await?;
                let approved=row.as_ref().is_some_and(|row|{
                    let Ok(card)=serde_json::from_str::<gate::FrozenDispatch>(&row.frozen_json) else{return false;};
                    let Ok(Some(rendered))=&prepared else{return false;};
                    row.state==crate::autopilot_store::DISPATCH_SETTLED && row.outcome.as_deref()==Some(gate::RESULT_SUCCESS)
                        && Some(&row.dispatch_id)==step.dispatch_id.as_ref() && row.approval_id.is_some()
                        && row.rule_hash==run.rule_hash && row.event_ref==run.event_ref && row.event_name==run.event_name
                        && card.digest()==row.frozen_digest && card.dispatch_id==row.dispatch_id && card.rule_id==rule.id
                        && card.rule_hash==run.rule_hash && card.event_ref==run.event_ref && card.event==run.event_name
                        && crate::odoo_events::assignee::for_card(rendered,&fields).is_ok_and(|action|action==card.action)
                });
                if !approved {return self.settle_run(&run,"stale_rule_changed",Some("approval_mismatch"),now).await;}
                gated=false;
            }
            let binding = match &prepared {
                Ok(Some(crate::autopilot_approval::FrozenAction::DraftMail { draft })) => {
                    let digest = draft_mail::binding(draft);
                    let expected = if step.state == STEP_PENDING { &draft.identity_digest } else { &digest };
                    if step.detail.as_deref() != Some(expected.as_str()) {
                        return self.settle_run(&run, "stale_rule_changed", Some("mail draft binding changed"), now).await;
                    }
                    Some(digest)
                }
                Ok(Some(frozen)) if task_action => Some(
                    serde_json::to_string(&task_action::intent(frozen, gated)?).map_err(|e| e.to_string())?
                ),
                _ => None,
            };
            if retry_task && (binding.is_none() || binding != step.detail) {
                return self.settle_run(&run, "invalid_state", Some("task intent changed"), now).await;
            }
            let approval_projection = if crate::autopilot_scope::is_protected_trigger(&run.event_name) && queue_action {
                use crate::autopilot_approval::FrozenAction;
                let (target, prompt, lane, skill) = match &prepared {
                    Ok(Some(FrozenAction::Delegate { target_agent, prompt, lane })) =>
                        (target_agent, prompt, lane, None),
                    Ok(Some(FrozenAction::RunSkill { target_agent, prompt, lane, skill_name, skill_hash: Some(hash) })) =>
                        (target_agent, prompt, lane, Some((skill_name.clone(), hash.clone()))),
                    _ => return self.settle_run(&run, "invalid_action", Some("approval queue rendering failed"), now).await,
                };
                let mut message = Self::prompt_queue_message(target, prompt, lane.clone(), Some(&message_id), now, Some(&rule));
                if run.event_name==crate::odoo_events::assignee::TRIGGER {
                    message.on_behalf_of=crate::odoo_events::assignee::principal(&self.home_dir,target)?;
                }
                message.payload = duduclaw_security::credential_detect::mask(&message.payload);
                Some(Projection { target: target.clone(), kind: step.step_type.clone(),
                    material_hash: material_hash(&message), skill })
            } else {
                None
            };
            // Reuse the approval executor's one-shot race seam after rendering.
            #[cfg(test)]
            {
                let hook = self.after_claim_hook.lock().unwrap_or_else(|p| p.into_inner()).take();
                if let Some(hook) = hook { hook(); }
            }
            if gated {
                if !matches!(step.state.as_str(), STEP_PENDING | STEP_RUNNING) {
                    return self.settle_run(&run, "invalid_state", Some("unexpected gated step state"), now).await;
                }
                match self.checked_run_step(&run, &fields, now, None, step.state == STEP_RUNNING, binding.as_deref(), None, &rule, &actions, true, false).await? {
                    Ok((true, _)) => {}
                    Ok((false, _)) => return Ok(()),
                    Err(denial) => return self.handle_step_denial(&run, may_defer, denial, now).await,
                }
                // Filing is not execution. Reacquire before consuming the decision.
                match prepared {
                    Ok(None) => {
                        if !self.finish_run_step(&run, STEP_SKIPPED, None, None, Self::next_run_step(&run), now).await? {
                            return Ok(());
                        }
                        if !self.store.claim_run(id, lease_owner(), now).await? { return Ok(()); }
                        continue;
                    }
                    Err(detail) => {
                        self.finish_run_step(&run, STEP_FAILED, Some(&detail), None,
                            RunNext::Settle { outcome: "step_failed".into(), detail: Some(detail.clone()) }, now).await?;
                    }
                    Ok(Some(frozen)) => {
                        let failure = if self.approval_broker.is_none() {
                            Some((crate::autopilot_approval::RESULT_BLOCKED,
                                "需要核准，但核准服務沒有接上；動作沒有執行".to_string()))
                        } else {
                            self.gate_step_on_approval(&rule, &run, frozen, &fields, lease_owner(), now).await
                                .err().map(|detail| (crate::autopilot_approval::RESULT_APPROVAL_ERROR, detail))
                        };
                        if let Some((outcome, detail)) = failure {
                            self.approval_notice(&run.rule_id, &run.rule_name, outcome, &detail).await;
                            self.finish_run_step(&run, STEP_FAILED, Some(&detail), None,
                                RunNext::Settle { outcome: outcome.into(), detail: Some(detail.clone()) }, now).await?;
                        }
                    }
                }
                return Ok(());
            }
            let mut reconciled = None;
            if step.state == STEP_RUNNING && wait_deadline.is_none() && !retry_task {
                if !queue_action {
                    let outcome = if matches!(step.step_type.as_str(), "notify" | "proactive_notify") {
                        "execution_uncertain"
                    } else { "unsupported_state" };
                    return self.settle_run(&run, outcome, None, now).await;
                }
                let queue = self.message_queue.as_ref().ok_or("message queue not available")?;
                match queue.get_by_id(&message_id).await? {
                    Some(existing) => {
                        use crate::autopilot_approval::FrozenAction;
                        // `prepared` was rendered above from the persisted fields,
                        // using the same sanitization and banners as a new step.
                        reconciled = Some(match &prepared {
                            Ok(Some(FrozenAction::Delegate { target_agent, prompt, lane }))
                            | Ok(Some(FrozenAction::RunSkill { target_agent, prompt, lane, .. })) => {
                                let expected = Self::prompt_queue_message(target_agent, prompt,
                                    lane.clone(), Some(&message_id), now, Some(&rule));
                                if approval_projection.as_ref().map_or_else(
                                    || existing.matches_enqueue(&expected),
                                    |projection| projection.material_hash == material_hash(&existing),
                                ) { Ok(()) }
                                else { Err("queue id delivery mismatch".to_string()) }
                            }
                            Err(error) => Err(error.clone()),
                            _ => Err("queue recovery could not render a delivery".to_string()),
                        });
                    }
                    None => {} // The existing running fence remains authoritative.
                }
            } else if step.state != STEP_PENDING && !retry_task && !(step.state == STEP_RUNNING && wait_deadline.is_some()) {
                return self.settle_run(&run, "unsupported_state", Some("unexpected current step state"), now).await;
            }
            let approval_message = approval_projection.as_ref().map(|projection|
                (message_id.as_str(), projection, step.state == STEP_RUNNING));
            let mut authority = match self.checked_run_step(&run, &fields, now, wait_deadline,
                retry_task || reconciled.is_some(), binding.as_deref(), approval_message, &rule, &actions, false, queue_action && step.state == STEP_RUNNING).await {
                Ok(Ok((true, proof))) => proof,
                Ok(Ok((false, _))) => return Ok(()),
                Ok(Err(denial)) => return self.handle_step_denial(&run, may_defer, denial, now).await,
                Err(error) => {
                    warn!(run_id = id, %error, "autopilot: fenced step transition failed; left for recovery");
                    return Err(error);
                }
            };
            // For notifications the committed running transition is the
            // durable one-shot admission. Never hold a lease across delivery.
            if !task_action && !queue_action || reconciled.is_some() {
                drop(authority.take());
            }
            if wait_deadline.is_some() {
                self.store.append_step_history(&AutopilotHistoryRow {
                    id: format!("run:{}:step:{}", run.run_id, run.step_index),
                    rule_id: run.rule_id.clone(), rule_name: run.rule_name.clone(), triggered_at: run_ts(now),
                    result: "step_done".into(), details: None,
                }).await?;
                return Ok(());
            }
            if let Some(verified) = reconciled {
                if let Err(detail) = verified {
                    return self.finish_run_step(&run, STEP_FAILED, Some(&detail), None,
                        RunNext::Settle { outcome: if approval_message.is_some() { "delivery_failed" } else { "step_failed" }.into(),
                            detail: Some(detail.clone()) }, now).await.map(|_| ());
                }
                if approval_message.is_some() {
                    self.store.park_approval_handoff(&run, lease_owner(), &message_id, now).await?;
                    return Ok(());
                }
                if !self.finish_run_step(&run, STEP_DONE, None, Some(&message_id), Self::next_run_step(&run), now).await? {
                    return Ok(());
                }
                if !self.store.claim_run(id, lease_owner(), now).await? { return Ok(()); }
                continue;
            }
            let queue_message_id = queue_action.then_some(message_id.as_str());
            let mut task_detail = None;
            let outcome = match prepared {
                Ok(None) => Ok(STEP_SKIPPED),
                Ok(Some(prepared)) if task_action => {
                    let proof = authority.as_ref().ok_or("missing automation task authority")?;
                    let receipt = self.perform_task_step(&rule, &run, &prepared, proof).await?;
                    task_detail = Some(receipt.detail());
                    Ok(STEP_DONE)
                }
                Ok(Some(prepared)) if queue_action => {
                    let publication = QueuePublication { run: &run, proof: authority.as_ref() };
                    let result = self.perform_with_authority(&prepared, queue_message_id, now,
                        Some(&rule), Some(publication)).await;
                    // Keep RM-138's authority failures on the existing recovery path.
                    if authority.is_some() { result?; Ok(STEP_DONE) }
                    else { result.map(|()| STEP_DONE) }
                }
                Ok(Some(prepared)) => self.perform_action_with_queue_id(&prepared, queue_message_id, now, Some(&rule)).await.map(|()| STEP_DONE),
                Err(error) => Err(error),
            };
            drop(authority);
            let outcome=outcome.map_err(|detail| if run.event_name==crate::odoo_events::assignee::TRIGGER {
                "odoo_delivery_failed".to_owned()
            }else{detail});
            match outcome {
                Ok(STEP_DONE) if approval_message.is_some() => {
                    self.store.park_approval_handoff(&run, lease_owner(), &message_id, now).await?;
                    return Ok(());
                }
                Ok(state) => {
                    if !self.finish_run_step(&run, state, task_detail.as_deref(), queue_message_id, Self::next_run_step(&run), now).await? {
                        return Ok(());
                    }
                }
                Err(detail) => {
                    self.finish_run_step(&run, STEP_FAILED, Some(&detail), None,
                        RunNext::Settle { outcome: if approval_message.is_some() { "delivery_failed" } else { "step_failed" }.into(),
                            detail: Some(detail.clone()) }, now).await?;
                    return Ok(());
                }
            }
            if !self.store.claim_run(id, lease_owner(), now).await? {
                return Ok(());
            }
        }
        Err("run exceeded bounded step advancement".into())
    }

    // Shared task authority precedes home admission, which precedes the
    // account, edition and rule fences. Recheck all identities under one lease.
    async fn webhook_admission(
        &self, action: &Value, fields: &serde_json::Map<String, Value>,
    ) -> Result<duduclaw_core::autonomy_gate::AdmissionGuard, Box<duduclaw_core::autonomy_gate::PauseInfo>> {
        use duduclaw_core::autonomy_gate::{self, AutonomyPath};
        #[cfg(test)]
        {
            let hook = self.before_webhook_admission_hook.lock().unwrap().take();
            if let Some(hook) = hook { hook(); }
        }
        let admission = autonomy_gate::admit_global(&self.home_dir, AutonomyPath::Autopilot).await?;
        self.autonomy_gate(action, fields)?;
        Ok(admission)
    }

    pub(super) async fn webhook_handoff<T>(
        &self, action: &Value, fields: &serde_json::Map<String, Value>,
        enqueue: impl FnOnce() -> Option<T>,
    ) -> Option<T> {
        let _admission = self.webhook_admission(action, fields).await.ok()?;
        enqueue()
    }

    // This callback can only queue the unpolled HTTP request. A failed
    // reservation or COMMIT discards it together with its driver.
    pub(super) fn webhook_enqueue(
        &self, proof: &TaskAuthority, run: &AutopilotRunRow,
        check: impl FnOnce(&AutopilotRuleRow) -> bool, enqueue: &mut dyn FnMut(),
    ) -> bool {
        proof.with_rule(&self.store, &run.rule_id, |fence, current| {
            if !webhook_rule_current(run, &current) || !fence.matches_running_webhook(run)?
                || !check(&current)
            {
                return Ok(Err(()));
            }
            enqueue();
            Ok(Ok(()))
        }).is_ok_and(|result| result.is_ok())
    }

    async fn deliver_webhook(
        &self, run: &AutopilotRunRow, rule: &AutopilotRuleRow, actions: &[Value],
        action: &Value, fields: &serde_json::Map<String, Value>,
    ) -> Result<(), String> {
        let denied = Delivery::NotSent.receipt();
        let Some(owner) = crate::autopilot_approval::task_owner(rule) else {
            return self.settle_run(run, "scope_denied", Some(&denied), Utc::now()).await;
        };
        // No DNS or TLS before provenance, field, and live account checks.
        if !run.gateway_origin || run.event_name != rule.trigger_event
            || self.autonomy_check(action, fields).is_err()
            || self.breaker_blocks_execution(&run.rule_id).await
            || !matches!(rule_window_decision(&self.home_dir, rule, Utc::now()), WindowDecision::Inside)
            || crate::handlers::validate_drive_file_rule(&self.home_dir, rule).is_err()
            || !matches!(self.task_authority(rule, actions, run.step_index, true).await, Ok(Some(_)))
        {
            return self.settle_run(run, "scope_denied", Some(&denied), Utc::now()).await;
        }
        let ready = autopilot_webhook::prepare(&self.home_dir, action, &run.event_name, owner, &Value::Object(fields.clone())).await;
        // Hold no database transaction over DNS, TLS or HTTP. Re-read the
        // rule and the editor after handshake, committing running before POST.
        let proof = match self.checked_run_step(run, fields, Utc::now(), None, false, None, None, rule, actions, false, false).await? {
            Ok((true, Some(proof))) => proof,
            Ok((true, None)) => return self.record_webhook(run, Delivery::NotSent, Utc::now()).await,
            Ok((false, _)) => return Ok(()),
            Err((outcome, _)) => return self.settle_run(run, &outcome, Some(&denied), Utc::now()).await,
        };
        // Keychain access precedes the final writer transaction. The
        // returned HTTP future owns only the connection and queued response.
        let Some(sealed) = ready.and_then(|r| r.seal()) else {
            drop(proof);
            return self.record_webhook(run, Delivery::NotSent, Utc::now()).await;
        };
        // Drive validation opens drive-watches.db and autonomy may read
        // the org store. Finish both before the terminal reservation. The
        // rule hash below binds the watch conditions and projected action.
        if crate::handlers::validate_drive_file_rule(&self.home_dir, rule).is_err()
            || self.autonomy_check(action, fields).is_err()
            || self.breaker_blocks_execution(&run.rule_id).await
        {
            drop(proof);
            return self.record_webhook(run, Delivery::NotSent, Utc::now()).await;
        }
        // The lease covers synchronous enqueue and ends before the HTTP response.
        let pending = self.webhook_handoff(action, fields, || {
            sealed.enqueue(&self.home_dir, move |enqueue| {
                self.webhook_enqueue(&proof, run, |current| {
                    autopilot_webhook::validate_registration(&self.home_dir, action, &run.event_name, owner).is_ok()
                        && matches!(rule_window_decision(&self.home_dir, current, Utc::now()), WindowDecision::Inside)
                        && duduclaw_core::gateway_instance::held(&self.home_dir)
                        && run.lease_until.as_deref().is_some_and(|until| until >= run_ts(Utc::now()).as_str())
                }, enqueue)
            })
        }).await;
        let delivery = match pending {
            Some(response) => response.await,
            None => Delivery::NotSent,
        };
        self.record_webhook(run, delivery, Utc::now()).await
    }

    async fn record_webhook(&self, run: &AutopilotRunRow, delivery: Delivery, now: DateTime<Utc>) -> Result<(), String> {
        let detail = delivery.receipt();
        let (state, next) = match delivery {
            Delivery::Accepted(_) => (STEP_DONE, Self::next_run_step(run)),
            other => (STEP_FAILED, RunNext::Settle {
                outcome: if other == Delivery::NotSent { "delivery_failed" } else { "execution_uncertain" }.into(),
                detail: Some(detail.clone()),
            }),
        };
        self.finish_run_step(run, state, Some(&detail), None, next, now).await.map(|_| ())
    }

    fn next_run_step(run: &AutopilotRunRow) -> RunNext {
        if run.step_index + 1 == run.step_count {
            RunNext::Settle { outcome: "completed".into(), detail: None }
        } else {
            RunNext::Continue { step_index: run.step_index + 1 }
        }
    }

    async fn finish_run_step(
        &self, run: &AutopilotRunRow, state: &str, detail: Option<&str>, queue_id: Option<&str>,
        next: RunNext, now: DateTime<Utc>,
    ) -> Result<bool, String> {
        let settling = matches!(&next, RunNext::Settle { .. });
        let completion = self.store.complete_step_with_history(
            &run.run_id, lease_owner(), run.step_index, state, detail, queue_id, next, now,
        ).await?;
        if completion == StepCompletion::NotApplied { return Ok(false); }
        if settling { self.announce_run_notices_once(now).await?; }
        if completion == StepCompletion::TaskHistoryRecorded { return Ok(true); }
        self.store.append_step_history(&AutopilotHistoryRow {
            id: format!("run:{}:step:{}", run.run_id, run.step_index),
            rule_id: run.rule_id.clone(), rule_name: run.rule_name.clone(), triggered_at: run_ts(now),
            result: match state {
                STEP_DONE => "step_done", STEP_SKIPPED => "step_skipped", _ => "step_failed",
            }.into(), details: detail.map(str::to_owned),
        }).await?;
        Ok(true)
    }

    async fn settle_run(&self, run: &AutopilotRunRow, outcome: &str, detail: Option<&str>, now: DateTime<Utc>) -> Result<(), String> {
        if self.store.settle_claimed_run(&run.run_id, lease_owner(), outcome, detail, now).await? {
            self.announce_run_notices_once(now).await?;
        }
        Ok(())
    }

    /// Gateway-lock-owned outbox sweep. Retrying either durable audit write is safe.
    pub(super) async fn announce_run_notices_once(&self, now: DateTime<Utc>) -> Result<(), String> {
        if !duduclaw_core::gateway_instance::held(&self.home_dir) { return Ok(()); }
        for run in self.store.list_run_notices_due(now, crate::autopilot_approval::NOTICE_SWEEP_BATCH).await? {
            if let Err(error) = self.announce_run_notice(&run, now).await {
                warn!(run_id = %run.run_id, %error, "autopilot: run notice remains in outbox");
            }
        }
        Ok(())
    }

    async fn announce_run_notice(&self, run: &AutopilotRunRow, now: DateTime<Utc>) -> Result<(), String> {
        if crate::autopilot_scope::is_protected_trigger(&run.event_name) {
            return self.store.retire_local_run_notice(&run.run_id).await;
        }
        if crate::autopilot_scope::notice_targets(&self.home_dir, &self.store,
            &run.rule_id, run.owner_department.as_deref()).await.is_err()
        {
            return self.store.deny_run_notice(&run.run_id).await;
        }
        let outcome = run.outcome.as_deref().ok_or("settled run has no outcome")?;
        let summary = match outcome {
            "missed_late" => format!("自動化規則「{}」系統停機超過一小時，後續步驟沒有補做", run.rule_name),
            "execution_uncertain" => format!("自動化規則「{}」在執行步驟時中斷，為避免重複沒有重送，請確認", run.rule_name),
            "completed" => format!("自動化規則「{}」已完成所有步驟", run.rule_name),
            _ => format!("自動化規則「{}」已停止，後續步驟沒有執行", run.rule_name),
        };
        if run.notice_pending {
            self.store.append_step_history(&AutopilotHistoryRow {
                id: format!("run:{}:outcome", run.run_id), rule_id: run.rule_id.clone(), rule_name: run.rule_name.clone(),
                triggered_at: run.updated_at.clone(), result: outcome.into(), details: run.detail.clone(),
            }).await?;
            self.task_store.append_activity_once(&ActivityRow {
                id: format!("run:{}:outcome", run.run_id), event_type: "autopilot_triggered".into(),
                agent_id: "autopilot".into(), task_id: None, summary: summary.clone(), timestamp: run.updated_at.clone(),
                metadata: Some(serde_json::json!({"rule_id": run.rule_id, "run_id": run.run_id,
                    "outcome": outcome, "success": outcome == "completed"}).to_string()),
            }).await?;
            self.store.clear_run_notice_pending(&run.run_id).await?;
        }
        if run.notice_push_state.as_deref() != Some("pending")
            || !self.store.lease_run_notice_push(&run.run_id, now).await?
        {
            return Ok(());
        }
        let attempt = run.notice_push_attempts + 1;
        let body = crate::goal_state::xml_escape(&summary);
        #[cfg(test)]
        {
            // Never deliver to real channels from a unit test, even without a hook.
            let pusher = self.notice_pusher.lock().unwrap_or_else(|p| p.into_inner()).clone();
            let result = pusher.map(|push| push(&run.rule_id, &body))
                .unwrap_or(crate::autopilot_approval::NoticePush::NoTarget);
            self.store.record_run_notice_push(&run.run_id, attempt, result, now).await?;
        }
        #[cfg(not(test))]
        {
            let store = self.store.clone();
            let home = self.home_dir.clone();
            let run_id = run.run_id.clone();
            let rule_id = run.rule_id.clone();
            let department = run.owner_department.clone();
            tokio::spawn(async move {
                let result = crate::autopilot_approval::push_scoped_notice(&home, &store, &rule_id, department.as_deref(), &body).await;
                if let Err(error) = store.record_run_notice_push(&run_id, attempt, result, Utc::now()).await {
                    warn!(%run_id, %error, "autopilot: run notice result not recorded; lease will expire");
                }
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod odoo_queue_publication_tests {
    use super::*;
    use serde_json::json;

    fn fixture(now: DateTime<Utc>) -> (AutopilotRuleRow, AutopilotRunRow, serde_json::Map<String, Value>) {
        let fields = json!({
            "event": crate::odoo_events::assignee::TRIGGER,
            "event_id": "fixture-event",
            "agent_id": "plain",
            "model": "sale.order",
            "record_id": 42,
        })
        .as_object()
        .unwrap()
        .clone();
        let rule: AutopilotRuleRow = serde_json::from_value(json!({
            "id": "odoo-fixture",
            "name": "Odoo fixture",
            "enabled": true,
            "trigger_event": crate::odoo_events::assignee::TRIGGER,
            "conditions": "{}",
            "action": json!({"type": "steps", "steps": [{
                "type": "delegate", "target_agent": "$odoo_assignee", "prompt": "Review"
            }]}).to_string(),
            "created_at": run_ts(now),
            "trigger_count": 0,
        }))
        .unwrap();
        let id = DurableDelivery::Odoo("fixture-event").run_id(&rule.id);
        let run: AutopilotRunRow = serde_json::from_value(json!({
            "run_id": id,
            "rule_id": rule.id,
            "rule_name": rule.name,
            "rule_hash": rule_revision_hash(&rule),
            "event_name": rule.trigger_event,
            "event_ref": event_ref(&rule.trigger_event, &fields),
            "dedupe_key": id,
            "fields_json": serde_json::to_string(&fields).unwrap(),
            "state": RUN_RUNNING,
            "step_index": 0,
            "step_count": 1,
            "gateway_origin": true,
            "notice_pending": false,
            "notice_push_attempts": 0,
            "created_at": run_ts(now),
            "updated_at": run_ts(now),
        }))
        .unwrap();
        (rule, run, fields)
    }

    #[test]
    fn odoo_queue_identity_preserves_frozen_event_without_enabling_replay() {
        let (rule, run, mut fields) = fixture(Utc::now());
        assert!(run_event_identity_matches(&run, &fields));
        let action: Value = serde_json::from_str(&rule.action).unwrap();
        assert!(!replayable(run.event_origin(), &rule, &run.event_name, &action, &fields));
        let mut replay_control = rule.clone();
        replay_control.trigger_event = crate::autopilot_store::budget_events::TRIGGER.into();
        let mut control_fields = fields.clone();
        control_fields.insert("event".into(), json!(replay_control.trigger_event));
        assert!(replayable(
            run.event_origin(), &replay_control, &replay_control.trigger_event, &action, &control_fields,
        ));

        let mut wrong_dedupe = run.clone();
        wrong_dedupe.dedupe_key.push_str(":different");
        assert!(!run_event_identity_matches(&wrong_dedupe, &fields));

        fields.insert("event_id".into(), json!("new-event"));
        let mut wrong_event = run;
        wrong_event.event_ref = event_ref(&wrong_event.event_name, &fields);
        assert!(!run_event_identity_matches(&wrong_event, &fields));
    }

    #[tokio::test]
    async fn odoo_queue_publication_rejects_stale_event_and_disabled_rule_before_io() {
        let home = crate::fs_safe::gateway_test_home();
        let home = home.path();
        let store = Arc::new(AutopilotStore::open(home).unwrap());
        let tasks = Arc::new(TaskStore::open(home).unwrap());
        let queue = Arc::new(MessageQueue::open(home).unwrap());
        let (_tx, rx) = tokio::sync::broadcast::channel(1);
        let engine = AutopilotEngine::new(home.to_owned(), store.clone(), tasks, Some(queue.clone()), rx);
        let now = Utc::now();
        let (rule, run, mut fields) = fixture(now);
        let mut disabled_rule = rule.clone();
        disabled_rule.enabled = false;
        store.insert_rule(&disabled_rule).await.unwrap();
        let msg = AutopilotEngine::prompt_queue_message(
            "plain", "Review", None, Some("fixture-queue"), now, Some(&rule),
        );
        fields.insert("event_id".into(), json!("stale-event"));
        let mut stale = run.clone();
        stale.event_ref = event_ref(&stale.event_name, &fields);
        stale.fields_json = serde_json::to_string(&fields).unwrap();

        let refusal = engine.publish_run_queue(
            &queue, &msg, QueuePublication { run: &stale, proof: None }, now,
        ).await.unwrap_err();
        assert_eq!(refusal, "invalid Odoo queue identity");

        let refusal = engine.publish_run_queue(
            &queue, &msg, QueuePublication { run: &run, proof: None }, now,
        ).await.unwrap_err();
        assert_eq!(refusal, "queue rule changed");
        assert!(queue.pending_messages(100).await.unwrap().is_empty());
    }
}
