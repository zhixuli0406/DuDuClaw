//! Persistent queue producer, interactive-aware dispatcher, lock-acquisition
//! edge recovery, and timeout/queue-full notifications for RM-256 WP2.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration as StdDuration;

use chrono::{DateTime, Duration, Utc};
use tracing::{info, warn};

use super::{
    AgentInvoker, CronScheduler, DeliveryOccurrence, MAIL_TRIAL, RealAgentInvoker,
    delivery_failure_generation, dispatch_cron_task_checked, dispatch_cron_task_inner, routed,
    with_routed_launch,
};
use crate::cron_config::CronConfig;
use crate::cron_store::{
    CronStore, CronTaskRow, EnqueueOutcome, EnqueueRequest, QueueRunStatus, QueueRunSubstatus,
    QueueSettlement, QueueTriggerSource, QueuedRunRow,
};

/// Minimum interval between repeated queue-full admin/owner notices (5 minutes).
const QUEUE_FULL_NOTICE_COOLDOWN_SECS: i64 = 300;
/// Retention window for terminal `cron_run_queue` rows (7 days).
const TERMINAL_RETENTION_SECS: i64 = 7 * 86_400;
/// Interval between daily terminal-row prune passes (24 hours).
const PRUNE_INTERVAL_SECS: i64 = 86_400;
/// Upper bound on dispatcher idle/retry wait when no notify fires.
const DISPATCHER_MAX_SLEEP_MS: u64 = 5_000;
/// Backoff after a `SQLITE_BUSY` claim error (after releasing `SlotGuard`).
const CLAIM_BUSY_BACKOFF_MS: u64 = 100;

tokio::task_local! {
    pub(super) static QUEUE_EXECUTION_OUTCOME: std::cell::RefCell<
        Option<(QueueRunStatus, Option<QueueRunSubstatus>, Option<String>)>
    >;
}

/// Record the fine-grained execution outcome for a queued run when running
/// inside [`QUEUE_EXECUTION_OUTCOME`]. No-op for manual or standalone runs.
pub(super) fn record_queue_outcome(
    status: QueueRunStatus,
    substatus: Option<QueueRunSubstatus>,
    error: Option<String>,
) {
    let _ = QUEUE_EXECUTION_OUTCOME.try_with(|cell| {
        *cell.borrow_mut() = Some((status, substatus, error));
    });
}

/// Summary of one producer pass over due schedules and pending owner-ask resumes.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct ProducerTickReport {
    pub enqueued: usize,
    pub duplicates: usize,
    pub queue_full: usize,
    pub resumes_enqueued: usize,
}

/// Outcome of one dispatcher step.
pub(crate) enum DispatchStepOutcome {
    NotLockHolder,
    Dispatched {
        run_id: String,
        task_id: String,
        join_handle: tokio::task::JoinHandle<()>,
    },
    DeferredInteractive {
        cooldown_remaining_ms: Option<u64>,
    },
    AtCapacity,
    QueueEmpty,
    StoreBusy,
    StoreError(String),
}

/// Resolve the best-effort owner `user_id` for timeout / queue-full notices.
pub(super) fn resolve_owner_user_id(task: &CronTaskRow) -> Option<String> {
    task.scoped_by_user_id
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            task.created_by_user_id
                .as_deref()
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            task.on_behalf_of
                .as_deref()
                .and_then(|raw| raw.strip_prefix("user:"))
                .filter(|s| !s.is_empty())
        })
        .map(str::to_owned)
}

async fn emit_cron_queue_event(home: &Path, action: &str, task_id: &str, run_id: Option<&str>) {
    let payload = match run_id {
        Some(rid) => serde_json::json!({
            "action": action,
            "id": task_id,
            "run_id": rid,
        }),
        None => serde_json::json!({
            "action": action,
            "id": task_id,
        }),
    };
    crate::dashboard_feedback::emit(home, crate::dashboard_feedback::EV_CRON_CHANGED, payload).await;
}

async fn notify_owner_or_admins(home: &Path, owner_user_id: Option<&str>, text: &str) {
    if let Some(uid) = owner_user_id.filter(|s| !s.is_empty()) {
        let send = tokio::time::timeout(
            StdDuration::from_secs(5),
            crate::notify_push::push_person_notice(home, uid, text),
        )
        .await;
        if send.is_err() {
            warn!(user_id = %uid, "cron queue owner notice timed out");
        }
        return;
    }

    let Ok(Some(db)) = crate::decision_notify::open_user_db(home) else {
        warn!("cron queue admin notice unavailable (user db inaccessible)");
        return;
    };
    use crate::maintenance::notify::{AdminNotifier, UserDbAdminNotifier};
    let notifier = UserDbAdminNotifier::new(home.to_path_buf(), Arc::new(db));
    match tokio::time::timeout(StdDuration::from_secs(5), notifier.notify_admins(text)).await {
        Ok(0) => warn!("cron queue admin notice not delivered to any admin"),
        Ok(_) => {}
        Err(_) => warn!("cron queue admin notice timed out"),
    }
}

async fn notify_queue_timeout(home: &Path, row: &QueuedRunRow) {
    let waited_secs = row
        .finished_at
        .unwrap_or(row.queue_deadline_at)
        .saturating_sub(row.enqueued_at)
        .max(0);
    let text = format!(
        "Scheduled task {} timed out while waiting in the cron queue after {}s (run {}).",
        row.task_id, waited_secs, row.id
    );
    notify_owner_or_admins(home, row.owner_user_id.as_deref(), &text).await;
    emit_cron_queue_event(home, "queue_timed_out", &row.task_id, Some(&row.id)).await;
}

impl CronScheduler {
    pub(super) fn is_lock_held(&self) -> bool {
        #[cfg(test)]
        if let Some(override_flag) = &self.test_lock_held {
            return override_flag.load(Ordering::Acquire);
        }
        duduclaw_core::gateway_instance::held(&self.home_dir)
    }

    /// Gate producer/dispatcher/recovery on `gateway_instance::held`. On a
    /// `false -> true` lock-acquisition edge, serializes `recover_on_startup`
    /// under `recovery_state` so concurrent producer/dispatcher tasks wait
    /// until startup recovery succeeds before scheduling or dispatching work.
    pub(crate) async fn ensure_lock_held_and_recover(&self, now_unix: i64) -> bool {
        if !self.is_lock_held() {
            let mut recovered = self.recovery_state.lock().await;
            *recovered = false;
            return false;
        }
        let report_opt = {
            let mut recovered = self.recovery_state.lock().await;
            if !self.is_lock_held() {
                *recovered = false;
                return false;
            }
            if *recovered {
                return true;
            }
            match self
                .store
                .recover_on_startup(now_unix, &self.worker_instance_id)
                .await
            {
                Ok(report) => {
                    *recovered = true;
                    Some(report)
                }
                Err(err) => {
                    warn!(error = %err, "cron_run_queue startup recovery failed; retrying next tick");
                    return false;
                }
            }
        };
        if let Some(report) = report_opt {
            info!(
                recovered_queued = report.recovered_queued.len(),
                cancelled_stale = report.cancelled_stale_queued,
                timed_out = report.timed_out_queued.len(),
                interrupted = report.interrupted_running.len(),
                receipt_recovered = report.recovered_via_receipt.len(),
                delivery_uncertain = report.delivery_uncertain.len(),
                "cron_run_queue startup recovery completed on gateway lock acquisition"
            );
            for expired in &report.timed_out_queued {
                notify_queue_timeout(&self.home_dir, expired).await;
            }
            if !report.recovered_queued.is_empty() {
                self.queue_notify.notify_one();
            }
            for row in report
                .interrupted_running
                .iter()
                .chain(report.delivery_uncertain.iter())
                .chain(report.recovered_via_receipt.iter())
            {
                emit_cron_queue_event(
                    &self.home_dir,
                    "recovered",
                    &row.task_id,
                    Some(&row.id),
                )
                .await;
            }
        }
        true
    }

    /// Producer pass: evaluate due scheduled tasks using `canonical_due_slot`
    /// (`catch_up_horizon = None` for legacy, `Some(1h)` for routed) and enqueue
    /// pending `owner_ask_resume` runs into `cron_run_queue`.
    pub(crate) async fn enqueue_due_tasks_at(&self, now: DateTime<Utc>) -> ProducerTickReport {
        let now_unix = now.timestamp();
        let mut report = ProducerTickReport::default();
        if !self.ensure_lock_held_and_recover(now_unix).await {
            return report;
        }

        let cfg = CronConfig::from_home(&self.home_dir);
        self.concurrency_gate.set_limit(cfg.max_concurrent);

        // 1. Enqueue pending owner-ask resumes individually (priority 5).
        report.resumes_enqueued = self.enqueue_owner_ask_resumes(now_unix, &cfg).await;
        if report.resumes_enqueued > 0 {
            self.queue_notify.notify_one();
        }

        // 2. Scan live schedules in memory (zero awaits while holding tasks lock).
        let candidates: Vec<(CronTaskRow, DateTime<Utc>, bool, Option<DeliveryOccurrence>)> = {
            let tasks = self.tasks.read().await;
            let mut due = Vec::new();
            for lt in tasks.iter() {
                let horizon = if lt.routed {
                    Some(Duration::hours(1))
                } else {
                    None
                };
                let Some(created_at) =
                    duduclaw_core::parse_created_at_for_slot(&lt.task.created_at, lt.routed)
                else {
                    continue;
                };
                let last_anchor = if lt.routed {
                    lt.last_routed_slot
                } else {
                    lt.last_run
                };
                let Some(slot) = duduclaw_core::canonical_due_slot(
                    &lt.schedule,
                    lt.cron_tz,
                    last_anchor,
                    created_at,
                    now,
                    horizon,
                ) else {
                    continue;
                };
                // P2-I6: reuse the exact canonical_due_slot for Telegram delivery receipts.
                let delivery_slot = if lt.routed {
                    None
                } else {
                    delivery_failure_generation(&lt.task)
                        .map(|generation| DeliveryOccurrence { slot, generation })
                };
                due.push((lt.task.clone(), slot, lt.routed, delivery_slot));
            }
            due
        };

        // 3. Persist each due occurrence into `cron_run_queue`.
        let mut advanced_anchors: Vec<(String, bool, DateTime<Utc>)> = Vec::new();
        for (task, slot, routed, delivery_slot) in candidates {
            let delivery_slot_json = delivery_slot
                .as_ref()
                .and_then(|occ| serde_json::to_string(occ).ok());
            let owner_user_id = resolve_owner_user_id(&task);
            let req = EnqueueRequest::scheduled(
                task.id.clone(),
                slot.timestamp(),
                owner_user_id.clone(),
                delivery_slot_json,
            );
            match self
                .store
                .enqueue_run(req, now_unix, cfg.max_queue_wait_secs, cfg.max_queue_depth)
                .await
            {
                Ok(EnqueueOutcome::Enqueued(row)) => {
                    info!(
                        id = %task.id,
                        name = %task.name,
                        run_id = %row.id,
                        slot = %slot.to_rfc3339(),
                        routed,
                        "cron task cadence due; persisted to cron_run_queue"
                    );
                    report.enqueued += 1;
                    advanced_anchors.push((task.id.clone(), routed, slot));
                    emit_cron_queue_event(&self.home_dir, "queued", &task.id, Some(&row.id)).await;
                }
                Ok(EnqueueOutcome::Duplicate) => {
                    report.duplicates += 1;
                    advanced_anchors.push((task.id.clone(), routed, slot));
                }
                Ok(EnqueueOutcome::QueueFull {
                    current_depth,
                    max_depth,
                }) => {
                    warn!(
                        id = %task.id,
                        current_depth,
                        max_depth,
                        "cron_run_queue full; skipping schedule enqueue"
                    );
                    report.queue_full += 1;
                    advanced_anchors.push((task.id.clone(), routed, slot));
                    self.maybe_notify_queue_full(
                        &task,
                        owner_user_id.as_deref(),
                        current_depth,
                        max_depth,
                        now_unix,
                    )
                    .await;
                    emit_cron_queue_event(&self.home_dir, "queue_full", &task.id, None).await;
                }
                Err(err) => {
                    warn!(id = %task.id, error = %err, "failed to enqueue due cron task");
                }
            }
        }

        if !advanced_anchors.is_empty() {
            let mut tasks = self.tasks.write().await;
            for (task_id, routed, slot) in advanced_anchors {
                if let Some(lt) = tasks.iter_mut().find(|lt| lt.task.id == task_id) {
                    if routed {
                        lt.last_routed_slot = Some(slot);
                    } else {
                        lt.last_run = Some(slot);
                    }
                }
            }
        }

        if report.enqueued > 0 {
            self.queue_notify.notify_one();
        }
        report
    }

    async fn enqueue_owner_ask_resumes(&self, now_unix: i64, cfg: &CronConfig) -> usize {
        use crate::owner_ask::schedule;
        let runs = match schedule::active_runs(&self.home_dir) {
            Ok(runs) => runs,
            Err(err) => {
                warn!(error = %err, "cron owner-ask resume scan failed");
                return 0;
            }
        };
        let mut enqueued = 0usize;
        for run in runs {
            let row = match self.store.get(&run.schedule_id).await {
                Ok(row) => row,
                Err(err) => {
                    warn!(schedule = %run.schedule_id, error = %err, "owner-ask resume store lookup failed");
                    continue;
                }
            };
            let Some(row) = row.filter(|row| schedule::matches_current(&run, row)) else {
                let _ = schedule::cancel(&self.home_dir, &run);
                continue;
            };
            match schedule::ready_to_resume(&self.home_dir, &run) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(error) => {
                    warn!(schedule = %run.schedule_id, %error, "owner-ask readiness check failed");
                    continue;
                }
            }
            let owner_user_id = resolve_owner_user_id(&row);
            let req = EnqueueRequest::owner_ask_resume(&run.schedule_id, &run.id, owner_user_id);
            match self
                .store
                .enqueue_run(req, now_unix, cfg.max_queue_wait_secs, cfg.max_queue_depth)
                .await
            {
                Ok(EnqueueOutcome::Enqueued(_)) => {
                    enqueued += 1;
                }
                Ok(EnqueueOutcome::Duplicate) => {}
                Ok(EnqueueOutcome::QueueFull {
                    current_depth,
                    max_depth,
                }) => {
                    warn!(
                        schedule = %run.schedule_id,
                        current_depth,
                        max_depth,
                        "cron_run_queue full; owner-ask resume deferred"
                    );
                }
                Err(err) => {
                    warn!(schedule = %run.schedule_id, error = %err, "failed to enqueue owner-ask resume");
                }
            }
        }
        enqueued
    }

    async fn maybe_notify_queue_full(
        &self,
        task: &CronTaskRow,
        owner_user_id: Option<&str>,
        current_depth: usize,
        max_depth: usize,
        now_unix: i64,
    ) {
        let prev = self.last_queue_full_notice_unix.load(Ordering::Acquire);
        if prev > 0 && now_unix.saturating_sub(prev) < QUEUE_FULL_NOTICE_COOLDOWN_SECS {
            return;
        }
        if self
            .last_queue_full_notice_unix
            .compare_exchange(prev, now_unix, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let text = format!(
            "Cron queue is full ({current_depth}/{max_depth}); skipped scheduled task {} ({}).",
            task.name, task.id
        );
        notify_owner_or_admins(&self.home_dir, owner_user_id, &text).await;
    }

    /// Execute one dispatcher pass: flush pending settlements, expire timed-out
    /// queued items, enforce `InteractiveActivityGate` deferral with
    /// anti-starvation (`max_defer_secs`), claim one row via CAS, and spawn its
    /// execution task with `SQLITE_BUSY` retry + `PendingSettlements` writeback.
    pub(crate) async fn dispatch_step_with_invoker(
        &self,
        now_unix: i64,
        invoker: Arc<dyn AgentInvoker>,
    ) -> DispatchStepOutcome {
        if !self.ensure_lock_held_and_recover(now_unix).await {
            return DispatchStepOutcome::NotLockHolder;
        }

        // 1. Flush buffered settlements from any earlier SQLITE_BUSY writeback failure.
        let _ = self
            .pending_settlements
            .drain_into_store(&self.store)
            .await;

        // 2. Sync live concurrency ceiling from config.
        let cfg = CronConfig::from_home(&self.home_dir);
        self.concurrency_gate.set_limit(cfg.max_concurrent);

        // 3. Expire queued runs past `queue_deadline_at` and send one-shot notices.
        match self.store.expire_timed_out_runs(now_unix).await {
            Ok(expired) => {
                for row in expired {
                    notify_queue_timeout(&self.home_dir, &row).await;
                }
            }
            Err(err) if err.is_busy() => return DispatchStepOutcome::StoreBusy,
            Err(err) => {
                warn!(error = %err, "cron_run_queue timeout sweep failed");
                return DispatchStepOutcome::StoreError(err.to_string());
            }
        }

        // 4. Periodic daily pruning of old terminal queue rows (keeps >= 7 days).
        let last_prune = self.last_prune_unix.load(Ordering::Acquire);
        if now_unix.saturating_sub(last_prune) >= PRUNE_INTERVAL_SECS
            && self
                .last_prune_unix
                .compare_exchange(last_prune, now_unix, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            if let Err(err) = self
                .store
                .prune_terminal_runs(now_unix.saturating_sub(TERMINAL_RETENTION_SECS))
                .await
            {
                warn!(error = %err, "cron_run_queue terminal prune failed");
            }
        }

        // 5. Evaluate InteractiveActivityGate and acquire an execution slot.
        let busy = cfg.interactive_priority
            && self
                .interactive_gate
                .is_busy(cfg.interactive_cooldown_secs);

        let (slot_guard, starvation_cutoff) = if !busy {
            match self.concurrency_gate.try_acquire() {
                Some(guard) => (guard, None),
                None => return DispatchStepOutcome::AtCapacity,
            }
        } else {
            // Stamp first_deferred_at ONCE on unstamped queued rows (zero write
            // amplification on subsequent ticks, never resets anti-starvation).
            if let Err(err) = self.store.mark_first_deferred_once(now_unix).await {
                if err.is_busy() {
                    return DispatchStepOutcome::StoreBusy;
                }
                warn!(error = %err, "failed to stamp first_deferred_at on queued runs");
            }

            if cfg.interactive_cron_concurrency > 0 {
                if let Some(guard) = self
                    .concurrency_gate
                    .try_acquire_under(cfg.interactive_cron_concurrency)
                {
                    (guard, None)
                } else {
                    // Interactive concurrency sub-cap reached: allow only starved runs.
                    match self.concurrency_gate.try_acquire() {
                        Some(guard) => (
                            guard,
                            Some(now_unix.saturating_sub(cfg.max_defer_secs as i64)),
                        ),
                        None => return DispatchStepOutcome::AtCapacity,
                    }
                }
            } else {
                // interactive_cron_concurrency == 0: allow only anti-starvation override.
                match self.concurrency_gate.try_acquire() {
                    Some(guard) => (
                        guard,
                        Some(now_unix.saturating_sub(cfg.max_defer_secs as i64)),
                    ),
                    None => return DispatchStepOutcome::AtCapacity,
                }
            }
        };

        // 6. CAS claim next eligible queued run (`queued` -> `running`, sets `started_at`).
        let claimed = match self
            .store
            .claim_next_run(&self.worker_instance_id, now_unix, starvation_cutoff)
            .await
        {
            Ok(Some(row)) => row,
            Ok(None) => {
                slot_guard.release_unclaimed();
                if busy {
                    let cooldown_remaining_ms = self.interactive_gate.cooldown_remaining_ms(
                        Utc::now().timestamp_millis(),
                        cfg.interactive_cooldown_secs,
                    );
                    return DispatchStepOutcome::DeferredInteractive {
                        cooldown_remaining_ms,
                    };
                }
                return DispatchStepOutcome::QueueEmpty;
            }
            Err(err) if err.is_busy() => {
                // Spec B.3.4: release SlotGuard BEFORE backing off on SQLITE_BUSY.
                slot_guard.release_unclaimed();
                return DispatchStepOutcome::StoreBusy;
            }
            Err(err) => {
                slot_guard.release_unclaimed();
                warn!(error = %err, "cron_run_queue claim_next_run failed");
                return DispatchStepOutcome::StoreError(err.to_string());
            }
        };

        // 7. Spawn execution holding `slot_guard`. Execution timeout starts NOW
        //    (`started_at` recorded by claim_next_run, separate from `enqueued_at`).
        let run_id = claimed.id.clone();
        let task_id = claimed.task_id.clone();
        emit_cron_queue_event(&self.home_dir, "running", &task_id, Some(&run_id)).await;

        let home = self.home_dir.clone();
        let store = Arc::clone(&self.store);
        let registry = Arc::clone(&self.registry);
        let reply_context = self.reply_context.clone();
        let pending = Arc::clone(&self.pending_settlements);

        let join_handle = tokio::spawn(async move {
            let _slot_guard = slot_guard;
            let outcome = execute_claimed_queue_run(
                &home,
                &store,
                &registry,
                reply_context,
                invoker.as_ref(),
                &claimed,
            )
            .await;

            let settlement = match outcome {
                Some((status, substatus, error)) => QueueSettlement::Finished {
                    run_id: claimed.id.clone(),
                    status,
                    substatus,
                    finished_at: Utc::now().timestamp(),
                    error,
                },
                None => QueueSettlement::ReleaseUnclaimedResume {
                    run_id: claimed.id.clone(),
                },
            };
            if let Err(err) = store
                .complete_run_with_retry(settlement, Some(pending.as_ref()))
                .await
            {
                warn!(
                    run_id = %claimed.id,
                    task_id = %claimed.task_id,
                    error = %err,
                    "cron_run_queue completion settlement failed"
                );
            }
            emit_cron_queue_event(&home, "finished", &claimed.task_id, Some(&claimed.id)).await;
        });

        DispatchStepOutcome::Dispatched {
            run_id,
            task_id,
            join_handle,
        }
    }

    /// Background dispatcher loop spawned by [`CronScheduler::run`].
    /// Uses lost-wakeup-free `Notified::enable()` before every gate check.
    pub(super) async fn run_dispatcher_loop(self: Arc<Self>) {
        let invoker: Arc<dyn AgentInvoker> = Arc::new(RealAgentInvoker);
        loop {
            // Pin and enable all three notification channels BEFORE checking
            // state so no human-turn finish, slot release, or enqueue wakeup
            // can ever be lost between check and await.
            let idle_notified = self.interactive_gate.notified();
            tokio::pin!(idle_notified);
            idle_notified.as_mut().enable();

            let slot_notified = self.concurrency_gate.notified();
            tokio::pin!(slot_notified);
            slot_notified.as_mut().enable();

            let queue_notified = self.queue_notify.notified();
            tokio::pin!(queue_notified);
            queue_notified.as_mut().enable();

            let now_unix = Utc::now().timestamp();
            match self
                .dispatch_step_with_invoker(now_unix, Arc::clone(&invoker))
                .await
            {
                DispatchStepOutcome::Dispatched { .. } => {
                    // Immediately probe for additional ready items if more slots are free.
                    continue;
                }
                DispatchStepOutcome::StoreBusy => {
                    tokio::time::sleep(StdDuration::from_millis(CLAIM_BUSY_BACKOFF_MS)).await;
                }
                DispatchStepOutcome::DeferredInteractive {
                    cooldown_remaining_ms,
                } => {
                    let wait_ms = cooldown_remaining_ms
                        .unwrap_or(DISPATCHER_MAX_SLEEP_MS)
                        .clamp(50, DISPATCHER_MAX_SLEEP_MS);
                    tokio::select! {
                        _ = idle_notified => {}
                        _ = slot_notified => {}
                        _ = queue_notified => {}
                        _ = tokio::time::sleep(StdDuration::from_millis(wait_ms)) => {}
                    }
                }
                DispatchStepOutcome::AtCapacity => {
                    tokio::select! {
                        _ = slot_notified => {}
                        _ = queue_notified => {}
                        _ = tokio::time::sleep(StdDuration::from_millis(DISPATCHER_MAX_SLEEP_MS)) => {}
                    }
                }
                DispatchStepOutcome::QueueEmpty
                | DispatchStepOutcome::NotLockHolder
                | DispatchStepOutcome::StoreError(_) => {
                    tokio::select! {
                        _ = queue_notified => {}
                        _ = idle_notified => {}
                        _ = self.reload_notify.notified() => {}
                        _ = tokio::time::sleep(StdDuration::from_millis(DISPATCHER_MAX_SLEEP_MS)) => {}
                    }
                }
            }
        }
    }
}

async fn execute_claimed_queue_run(
    home: &Path,
    store: &Arc<CronStore>,
    registry: &Arc<tokio::sync::RwLock<duduclaw_agent::registry::AgentRegistry>>,
    reply_context: Option<Arc<crate::channel_reply::ReplyContext>>,
    invoker: &dyn AgentInvoker,
    claimed: &QueuedRunRow,
) -> Option<(QueueRunStatus, Option<QueueRunSubstatus>, Option<String>)> {
    QUEUE_EXECUTION_OUTCOME
        .scope(std::cell::RefCell::new(None), async {
            match claimed.trigger_source {
                QueueTriggerSource::Scheduled => {
                    let task = match store.get(&claimed.task_id).await {
                        Ok(Some(row)) => row,
                        Ok(None) => {
                            return Some((
                                QueueRunStatus::Completed,
                                Some(QueueRunSubstatus::SkippedAutonomy),
                                Some("task_deleted".into()),
                            ));
                        }
                        Err(err) => {
                            return Some((QueueRunStatus::Failed, None, Some(err)));
                        }
                    };
                    let is_routed = store.has_routed_source(&task.id).await.unwrap_or(false);
                    let launch = if is_routed {
                        claimed
                            .scheduled_slot_unix
                            .and_then(|ts| DateTime::<Utc>::from_timestamp(ts, 0))
                            .and_then(|slot| {
                                reply_context.map(|ctx| routed::Launch {
                                    ctx,
                                    trigger: routed::Trigger::Slot(slot),
                                })
                            })
                    } else {
                        None
                    };
                    let delivery_slot: Option<DeliveryOccurrence> = claimed
                        .delivery_slot_json
                        .as_deref()
                        .and_then(|raw| serde_json::from_str(raw).ok());

                    with_routed_launch(
                        launch,
                        dispatch_cron_task_inner(
                            home,
                            store,
                            registry,
                            &task,
                            invoker,
                            None,
                            None,
                            delivery_slot,
                        ),
                    )
                    .await;
                }
                QueueTriggerSource::OwnerAskResume => {
                    if !execute_claimed_owner_ask_resume(home, store, registry, invoker, claimed).await {
                        return None;
                    }
                }
            }

            Some(QUEUE_EXECUTION_OUTCOME
                .with(|cell| cell.borrow_mut().take())
                .unwrap_or((
                    QueueRunStatus::Completed,
                    Some(QueueRunSubstatus::SkippedAutonomy),
                    None,
                )))
        })
        .await
}

/// Returns false when the owner-ask claim was declined and its key can be released.
async fn execute_claimed_owner_ask_resume(
    home: &Path,
    store: &Arc<CronStore>,
    registry: &Arc<tokio::sync::RwLock<duduclaw_agent::registry::AgentRegistry>>,
    invoker: &dyn AgentInvoker,
    claimed: &QueuedRunRow,
) -> bool {
    use crate::owner_ask::schedule;
    let prefix = format!("resume:{}:", claimed.task_id);
    let Some(resume_run_id) = claimed.dedupe_key.strip_prefix(&prefix) else {
        record_queue_outcome(
            QueueRunStatus::Failed,
            None,
            Some("invalid_resume_dedupe_key".into()),
        );
        return true;
    };
    let runs = match schedule::active_runs(home) {
        Ok(runs) => runs,
        Err(err) => {
            record_queue_outcome(QueueRunStatus::Failed, None, Some(err));
            return true;
        }
    };
    let Some(run) = runs
        .into_iter()
        .find(|r| r.schedule_id == claimed.task_id && r.id == resume_run_id)
    else {
        record_queue_outcome(
            QueueRunStatus::Completed,
            Some(QueueRunSubstatus::SkippedAutonomy),
            None,
        );
        return true;
    };
    let row = match store.get(&run.schedule_id).await {
        Ok(row) => row,
        Err(err) => {
            record_queue_outcome(QueueRunStatus::Failed, None, Some(err));
            return true;
        }
    };
    let Some(row) = row.filter(|row| schedule::matches_current(&run, row)) else {
        let _ = schedule::cancel(home, &run);
        record_queue_outcome(
            QueueRunStatus::Completed,
            Some(QueueRunSubstatus::SkippedAutonomy),
            None,
        );
        return true;
    };
    match schedule::claim(home, &run) {
        Ok(true) => {}
        Ok(false) => return false,
        Err(err) => {
            record_queue_outcome(QueueRunStatus::Failed, None, Some(err));
            return true;
        }
    }
    schedule::RESUMING
        .scope(
            run.clone(),
            MAIL_TRIAL.scope(
                run.source.trial,
                dispatch_cron_task_checked(home, store, registry, &row, invoker, None, None),
            ),
        )
        .await;
    if matches!(schedule::remains_claimed(home, &run), Ok(true)) {
        let _ = schedule::cancel(home, &run);
        let _ = store
            .record_autonomy_skip(
                &row.id,
                "Owner answer received, but current schedule permissions or conditions prevented resumption.",
            )
            .await;
        record_queue_outcome(
            QueueRunStatus::Completed,
            Some(QueueRunSubstatus::SkippedAutonomy),
            None,
        );
    }
    true
}
