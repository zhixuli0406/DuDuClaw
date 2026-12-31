//! Cron task scheduler — reads tasks from [`CronStore`], evaluates cron
//! expressions, and executes due tasks by calling the Claude CLI for the
//! target agent. Supports **hot reload** via a `tokio::sync::Notify` signal
//! so that dashboard/MCP edits take effect immediately instead of waiting
//! for the next baseline poll.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use cron::Schedule;
use tokio::sync::{Notify, RwLock};
use tracing::{info, warn};

use crate::claude_runner::call_claude_for_agent_with_type;
use crate::cron_store::{CronStore, CronTaskRow};
use duduclaw_agent::registry::AgentRegistry;
use duduclaw_core::autonomy_gate::{self, AutonomyPath};

pub(crate) mod routed;
pub use routed::is_routed_run_session;

/// Re-export the DB row type under the historical name so external callers
/// that used `cron_scheduler::CronTask` keep compiling. Prefer
/// [`crate::cron_store::CronTaskRow`] in new code.
pub type CronTask = CronTaskRow;

/// Abstraction over the single "call the agent and get its reply" step of a
/// cron task's execution. Extracting this seam lets the whole dispatch path
/// ([`dispatch_cron_task`] → [`execute_cron_task`] → run recording) be
/// unit-tested with a mock in place of the real Claude CLI call, so a test
/// can prove that a **run-now** goes through the exact same code as a
/// scheduled fire. Production always uses [`RealAgentInvoker`].
#[async_trait::async_trait]
pub trait AgentInvoker: Send + Sync {
    async fn invoke(
        &self,
        home_dir: &Path,
        registry: &Arc<RwLock<AgentRegistry>>,
        agent_id: &str,
        prompt: &str,
    ) -> Result<String, String>;
}

/// Employee dashboard cron uses the existing host runtime, so it may never
/// bypass an agent's task sandbox. Unknown agents fail closed. The same runner
/// still applies the agent's native sandbox, capabilities and runtime settings.
pub(crate) fn scoped_cron_target_allowed(registry: &AgentRegistry, agent: &str) -> bool {
    if agent == "default" { return false; }
    let Some(agent) = registry.get(agent) else { return false };
    if agent.config.container.sandbox_enabled { return false; }
    // Read the same effective configuration as runtime setup, not just a
    // potentially stale registry snapshot. Invalid/unreadable config is denied.
    duduclaw_core::agent_toml::read_effective_text(&agent.dir).ok()
        .and_then(|text| toml::from_str::<duduclaw_core::types::AgentConfig>(&text).ok())
        .is_some_and(|config| !config.container.sandbox_enabled)
}

/// Legacy/externally edited human-origin rows cannot bypass store admission.
/// Log counts only: never expose principal, id, cron text or prompt on refusal.
fn scoped_schedule_allowed(row: &CronTaskRow) -> bool {
    if crate::cron_store::requires_admission(row)
        && crate::cron_store::validate_scoped_schedule(row).is_err() {
        warn!(count = 1u64, "scoped cron schedule refused; execution skipped");
        return false;
    }
    true
}

/// Fixed reason stored on a refused human-origin row; shown to its owner/admin.
pub(crate) const SCOPED_SCHEDULE_SKIPPED: &str = "schedule skipped: its timezone has daylight-saving changes, \
    or the interval is under 15 minutes; an administrator must edit it";

fn scoped_schedule_skip_notice() -> &'static str {
    "有一筆成員排程已被略過：它的時區有夏令時間，或間隔少於 15 分鐘。請到「自動化」頁查看標示「已略過」的排程。"
}

/// [`scoped_schedule_allowed`], and on refusal record the fixed reason on the
/// row (`last_status`/`last_error`) so the refusal is visible. Written only
/// when the stored value differs, so the row is not rewritten every tick.
async fn scoped_schedule_admitted(home_dir: &Path, store: &CronStore, row: &CronTaskRow) -> bool {
    if scoped_schedule_allowed(row) {
        if row.last_status.as_deref() == Some("skipped") && row.last_error.as_deref() == Some(SCOPED_SCHEDULE_SKIPPED) {
            if store.clear_scoped_schedule_skip(&row.id).await.is_err() {
                warn!(count = 1u64, "scoped cron skip marker not cleared");
            }
        }
        return true;
    }
    if row.last_status.as_deref() != Some("skipped") || row.last_error.as_deref() != Some(SCOPED_SCHEDULE_SKIPPED) {
        match store.record_scoped_schedule_skip(&row.id, SCOPED_SCHEDULE_SKIPPED).await {
            Ok(true) => {
                let home = home_dir.to_path_buf();
                // Only the first write sends a notice; channel latency never blocks scheduling.
                tokio::spawn(async move {
                    use crate::maintenance::notify::{AdminNotifier, UserDbAdminNotifier};
                    let Ok(Some(db)) = crate::decision_notify::open_user_db(&home) else {
                        warn!("scoped cron skip notice unavailable");
                        return;
                    };
                    let notifier = UserDbAdminNotifier::new(home, Arc::new(db));
                    if notifier.notify_admins(scoped_schedule_skip_notice()).await == 0 {
                        warn!("scoped cron skip notice not delivered");
                    }
                });
            }
            Ok(false) => (),
            Err(_) => warn!(count = 1u64, "scoped cron refusal not recorded"),
        }
    }
    false
}

/// v1.81 P1g: the people a cron fire is for — manual-run principal,
/// `on_behalf_of`, last editor, creator (each may be absent).
pub(crate) fn cron_fire_principals(task: &CronTaskRow, scoped_principal: Option<&str>) -> [Option<String>; 4] {
    [
        scoped_principal.map(str::to_owned),
        task.on_behalf_of.clone(),
        task.scoped_by_user_id.clone(),
        task.created_by_user_id.clone(),
    ]
}

/// v1.81 P1g: [`crate::personal_visibility::fire_time_refusal`] for one cron
/// row: every recorded principal (manual-run principal, `on_behalf_of`,
/// editor, creator) must be the target's CURRENT Personal owner. A row with
/// no recorded person (legacy / MCP-created) never runs on a Personal
/// employee in protected mode. `None` = allowed.
pub(crate) async fn cron_fire_time_refusal(
    home: &Path,
    task: &CronTaskRow,
    scoped_principal: Option<&str>,
) -> Option<&'static str> {
    if !crate::runtime_readiness::isolation_active() {
        return None;
    }
    let home = home.to_path_buf();
    let target = task.agent_id.clone();
    let principals = cron_fire_principals(task, scoped_principal);
    tokio::task::spawn_blocking(move || {
        let principals: Vec<Option<&str>> = principals.iter().map(Option::as_deref).collect();
        crate::personal_visibility::fire_time_refusal(&home, true, &principals, None, &target)
    })
    .await
    .unwrap_or(Some(crate::personal_visibility::OWNERSHIP_UNAVAILABLE))
}

/// Production [`AgentInvoker`]: routes through the normal per-agent Claude
/// dispatch (`call_claude_for_agent_with_type`) tagged as a `Cron` request.
/// Zero-sized, so it is cheap to construct per spawned task.
pub struct RealAgentInvoker;

#[async_trait::async_trait]
impl AgentInvoker for RealAgentInvoker {
    async fn invoke(
        &self,
        home_dir: &Path,
        registry: &Arc<RwLock<AgentRegistry>>,
        agent_id: &str,
        prompt: &str,
    ) -> Result<String, String> {
        // Cron needs the platform tools, so it stays on the host — but never
        // silently for a sandbox-enabled employee (registry read, no file I/O).
        let sandboxed = crate::task_sandbox::sandbox_enabled_in_registry(registry, agent_id).await;
        crate::task_sandbox::note_not_applied(
            home_dir,
            agent_id,
            sandboxed,
            crate::task_sandbox::HostPath::Cron,
            crate::task_sandbox::HostAction::RanOnHost,
        );
        crate::autonomous_runtime::scope(
            home_dir, agent_id, &[],
            call_claude_for_agent_with_type(
                home_dir,
                registry,
                agent_id,
                prompt,
                crate::cost_telemetry::RequestType::Cron,
            ),
        ).await
    }
}

pub(crate) mod concurrency;
mod queue_dispatch;
#[cfg(test)]
mod queue_dispatch_tests;
mod run_now_admission;
tokio::task_local! { static MAIL_TRIAL: bool; }

/// Baseline reload/fire-check interval. Hot reload via [`CronScheduler::reload_now`]
/// will wake the loop earlier; this interval is the safety net that picks up
/// changes made by *other processes* (e.g. the MCP subprocess writing directly
/// to the shared SQLite DB).
const TICK_INTERVAL_SECS: u64 = 30;

/// Wall-clock unix seconds of the scheduler loop's most recent wake-up
/// (0 = the loop has not started yet). Written on every tick and read by the
/// `/healthz` staleness probe, so a silently-dead scheduler flips the
/// container unhealthy instead of staying "Up (healthy)" forever while every
/// cron task is missed (2026-08 LWM incident,
/// docs/todo/TODO-cron-scheduler-sleep-drift.md).
pub static LAST_TICK_UNIX: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

/// In-memory representation with parsed schedule and last-run tracking.
struct LiveTask {
    task: CronTaskRow,
    schedule: Schedule,
    /// Parsed `cron_timezone` from the DB row. `None` means UTC (legacy).
    /// An invalid IANA name becomes `None` with a warn-level log at load
    /// time — the task continues to fire in UTC instead of going silent.
    cron_tz: Option<chrono_tz::Tz>,
    last_run: Option<chrono::DateTime<Utc>>,
    routed: bool,
    last_routed_slot: Option<DateTime<Utc>>,
}

/// Cron scheduler that loads tasks from a [`CronStore`] and fires them on time.
pub struct CronScheduler {
    home_dir: PathBuf,
    store: Arc<CronStore>,
    registry: Arc<RwLock<AgentRegistry>>,
    tasks: Arc<RwLock<Vec<LiveTask>>>,
    concurrency_gate: Arc<concurrency::DynamicConcurrencyGate>,
    run_now_admission: Arc<run_now_admission::RunNowAdmission>,
    pending_settlements: Arc<crate::cron_store::PendingSettlements>,
    worker_instance_id: String,
    recovery_state: tokio::sync::Mutex<bool>,
    queue_notify: Arc<Notify>,
    interactive_gate: Arc<crate::interactive_activity::InteractiveActivityGate>,
    last_queue_full_notice_unix: std::sync::atomic::AtomicI64,
    last_prune_unix: std::sync::atomic::AtomicI64,
    /// Fired by [`CronScheduler::reload_now`] to wake the run loop for an
    /// immediate reload. Consumed inside a `tokio::select!`.
    reload_notify: Arc<Notify>,
    workflow_service: Option<Arc<crate::workflow::WorkflowService>>,
    reply_context: Option<Arc<crate::channel_reply::ReplyContext>>,
    #[cfg(test)]
    test_manual_invoker: Option<Arc<dyn AgentInvoker>>,
    #[cfg(test)]
    test_lock_held: Option<Arc<std::sync::atomic::AtomicBool>>,
    recovery: Arc<tokio::sync::Semaphore>,
}

impl CronScheduler {
    pub fn new(
        home_dir: PathBuf,
        store: Arc<CronStore>,
        registry: Arc<RwLock<AgentRegistry>>,
    ) -> Self {
        let cfg = crate::cron_config::CronConfig::from_home(&home_dir);
        let interactive_gate = crate::interactive_activity::gate_for_home(&home_dir);
        Self {
            home_dir,
            store,
            registry,
            tasks: Arc::new(RwLock::new(Vec::new())),
            concurrency_gate: Arc::new(concurrency::DynamicConcurrencyGate::new(
                cfg.max_concurrent,
            )),
            run_now_admission: Arc::new(run_now_admission::RunNowAdmission::default()),
            pending_settlements: Arc::new(crate::cron_store::PendingSettlements::new()),
            worker_instance_id: uuid::Uuid::new_v4().to_string(),
            recovery_state: tokio::sync::Mutex::new(false),
            queue_notify: Arc::new(Notify::new()),
            interactive_gate,
            last_queue_full_notice_unix: std::sync::atomic::AtomicI64::new(0),
            last_prune_unix: std::sync::atomic::AtomicI64::new(0),
            reload_notify: Arc::new(Notify::new()),
            workflow_service: None,
            reply_context: None,
            #[cfg(test)]
            test_manual_invoker: None,
            #[cfg(test)]
            test_lock_held: None,
            recovery: Arc::new(tokio::sync::Semaphore::new(1)),
        }
    }

    /// Inject the same production workflow service used by queue dispatch.
    /// Useful when the CLI executable is configured explicitly rather than current_exe.
    pub fn with_workflow_service(mut self, service: Arc<crate::workflow::WorkflowService>) -> Self {
        self.workflow_service = Some(service);
        self
    }

    pub(crate) async fn requires_routed_request(&self, task_id: &str) -> Result<bool, String> {
        self.store.has_routed_source(task_id).await
    }

    pub(crate) async fn run_now_metadata(&self, task_id: &str) -> Result<(String, bool), String> {
        let row = self.store.get(task_id).await?.ok_or("cron task missing")?;
        Ok((row.name, self.store.workflow_binding(task_id).await?.is_some()))
    }

    /// Actual routine tick, shared by the live scheduler and recovery callers.
    /// Missed occurrences coalesce to the latest slot in the past 24 hours;
    /// older slots are deliberately skipped, never replayed as a burst.
    /// Cursor advancement follows durable enqueue, so restart retries the same trigger.
    pub async fn tick_at(&self, now: DateTime<Utc>) -> Result<Vec<String>, String> {
        let mut runs = Vec::new();
        let mut errors = Vec::new();
        for row in self.store.list_enabled().await? {
            if !scoped_schedule_admitted(&self.home_dir, &self.store, &row).await { continue; }
            let Some((_, material_hash)) = self.store.workflow_binding(&row.id).await? else { continue };
            let outcome: Result<Option<String>, String> = async {
                let mut cursor = self.store.routine_cursor(&row.id, &material_hash).await?;
                // Occurrences older than the catch-up window are given up on
                // once, with a durable record, instead of vanishing silently.
                if let Some((from, to, slots)) = routine_skipped_slots(&row, cursor, now)? {
                    self.store
                        .record_routine_skip(&row.id, &material_hash, from, to, slots)
                        .await?;
                    warn!(id = %row.id, slots, "workflow routine occurrences skipped beyond catch-up window");
                    cursor = to;
                }
                let Some(slot) = latest_routine_slot(&row, cursor, now)? else { return Ok(None) };
                if let Err(pause) = cron_autonomy_check(&self.home_dir, &self.registry, &row.agent_id).await {
                    if crate::entry_gate::background_refusal_code(&pause).is_some() {
                        self.store.record_run(&row.id, false, Some(&pause)).await?;
                    } else {
                        self.store.record_autonomy_skip(&row.id, &pause).await?;
                    }
                    self.store.advance_routine_cursor(&row.id, &material_hash, slot.timestamp()).await?;
                    return Ok(None);
                }
                let trigger = crate::workflow::Trigger::Scheduled {
                    cron_id: row.id.clone(),
                    timezone: row.cron_timezone.clone().ok_or("workflow cron timezone missing")?,
                    scheduled_at: slot.to_rfc3339(),
                };
                let run = enqueue_routine_trigger(
                    &self.home_dir,
                    &self.store,
                    &self.registry,
                    &row.id,
                    trigger,
                    self.workflow_service.as_deref()
                )
                .await?;
                self.store
                    .advance_routine_cursor(&row.id, &material_hash, slot.timestamp())
                    .await?;
                Ok(Some(run))
            }.await;
            match outcome {
                Ok(Some(run)) => runs.push(run),
                Ok(None) => (),
                Err(error) => {
                    // One routine's failure never stops the others, and the
                    // same refusal is recorded once, not every tick.
                    if row.last_error.as_deref() != Some(error.as_str()) {
                        if let Err(e) = self.store.record_run(&row.id, false, Some(&error)).await {
                            warn!(id = %row.id, error = %e, "routine refusal not recorded");
                        }
                    }
                    errors.push(format!("{}: {error}", row.id));
                }
            }
        }
        if errors.is_empty() { Ok(runs) } else { Err(errors.join("; ")) }
    }

    /// Caller-stable manual request id is independent of all scheduled slots.
    pub async fn run_now_with_request_id(&self, task_id: &str, request_id: &str) -> Result<String, String> {
        if request_id.is_empty() || request_id.len() > 256 { return Err("invalid routine request id".into()); }
        if self.store.workflow_binding(task_id).await?.is_some() {
            return enqueue_routine_trigger(
                &self.home_dir,
                &self.store,
                &self.registry,
                task_id,
                crate::workflow::Trigger::Manual {
                    request_id: request_id.into()
                },
                self.workflow_service.as_deref()
            )
            .await;
        }
        self.run_now_legacy(task_id).await
    }

    pub(crate) async fn run_now_as(
        &self, task_id: &str, request_id: &str, actor: &duduclaw_auth::UserContext,
    ) -> Result<String, String> {
        if self.store.workflow_binding(task_id).await?.is_some() {
            return self.run_now_with_request_id(task_id, request_id).await;
        }
        if request_id.is_empty() || request_id.len() > 256 || actor.user_id.is_empty() {
            return Err("invalid cron manual launch".into());
        }
        if self.store.has_routed_source(task_id).await? {
            let row = self.store.get(task_id).await?.ok_or("cron task missing")?;
            return self.run_now_routed(row, request_id, actor, Arc::new(RealAgentInvoker)).await;
        }
        self.run_now_legacy(task_id).await
    }

    /// Signal the run loop to reload from the store **immediately**. Safe to
    /// call from any thread; returns instantly and never blocks.
    pub fn reload_now(&self) {
        self.reload_notify.notify_one();
    }

    /// Await the same loader used by the running scheduler and inspect its
    /// effective cache. Merely signalling reload is insufficient for migration.
    pub(crate) async fn migration_reload_readback(&self,row:&CronTaskRow,enabled:bool)->Result<(),String> {
        self.store.list_enabled().await?;
        self.reload().await;
        let live=self.tasks.read().await;
        let found=live.iter().find(|t|t.task.id==row.id);
        if !enabled {return if found.is_none() {Ok(())} else {Err("schedule remains in live cache".into())};}
        let task=&found.ok_or("schedule missing from live cache")?.task;
        if task.name!=row.name || task.agent_id!=row.agent_id || task.cron!=row.cron || task.task!=row.task
            || task.cron_timezone!=row.cron_timezone || task.on_behalf_of!=row.on_behalf_of || task.trigger_kind!="time" {
            return Err("effective schedule differs".into());
        }
        Ok(())
    }

    /// Trigger a **single immediate execution** of the task with `task_id`
    /// ("run now" / "test execution"). The run goes through the exact same
    /// [`dispatch_cron_task`] path a scheduled fire uses — same trigger gate,
    /// same delegation env, same channel delivery, same run recording — so
    /// the outcome lands in the store's run history just like any other fire.
    ///
    /// Legacy prompt tasks can be tested regardless of `enabled`. Typed
    /// routines require an enabled row plus current activation authority and
    /// return their durable workflow run id synchronously. Legacy tasks respect the same concurrency
    /// semaphore as scheduled fires. The execution is spawned in the
    /// background and this returns immediately with the task's display name;
    /// the caller (dashboard RPC) polls the run history to see the result.
    /// Exact routed schedules require the dashboard user's authority and a
    /// request ID. This unauthenticated helper refuses a routed launch.
    pub async fn run_now(&self, task_id: &str) -> Result<String, String> {
        // E-H4: a workflow routine's manual run is keyed by the caller's
        // request id so a retry reconnects to the same run; a fresh random id
        // here would start a second run on every retry.
        if self.store.workflow_binding(task_id).await?.is_some() {
            return Err(WORKFLOW_MANUAL_REQUEST_ID_REQUIRED.into());
        }
        self.run_now_legacy(task_id).await
    }

    /// Routed run-now returns only after the real dispatch reaches (or
    /// refuses) runtime entry. Merely spawning a task is not a receipt.
    pub(crate) async fn run_now_routed_member(
        &self, row: CronTaskRow, request_id: &str, actor: &duduclaw_auth::UserContext,
    ) -> Result<String, String> {
        #[cfg(test)]
        if let Some(invoker) = &self.test_manual_invoker {
            return self.run_now_routed(row, request_id, actor, invoker.clone()).await;
        }
        self.run_now_routed(row, request_id, actor, Arc::new(RealAgentInvoker)).await
    }

    async fn run_now_routed(
        &self, row: CronTaskRow, request_id: &str, actor: &duduclaw_auth::UserContext,
        invoker: Arc<dyn AgentInvoker>,
    ) -> Result<String, String> {
        if request_id.is_empty() || request_id.trim() != request_id
            || request_id.len() > 256 || request_id.chars().any(char::is_control)
        {
            return Err("routed Cron requires a stable request_id".into());
        }
        let ctx = self.reply_context.clone().ok_or("Cron gateway context unavailable")?;
        let schedule_revision = routed::check_manual_actor(&ctx, &self.store, &row, actor).await?;
        let admission = self.run_now_admission.admit(&actor.user_id, &row.id, &self.concurrency_gate)?;
        let principal = format!("user:{}", actor.user_id);
        let launch = routed::Launch {
            ctx,
            trigger: routed::Trigger::Manual {
                request: request_id.into(),
                actor: actor.user_id.clone(),
                credential_epoch: actor.credential_epoch,
                schedule_revision,
            },
        };
        let (reply, accepted) = tokio::sync::oneshot::channel();
        let name = row.name.clone();
        let home = self.home_dir.clone();
        let store = self.store.clone();
        let registry = self.registry.clone();
        tokio::spawn(async move {
            let _admission = admission;
            routed::START_REPLY.scope(std::cell::RefCell::new(Some(reply)), Box::pin(
                with_routed_launch(Some(launch), dispatch_cron_task_checked(
                    &home, &store, &registry, &row, invoker.as_ref(), None, Some(&principal),
                )),
            )).await;
        });
        accepted.await.map_err(|_| "Cron run was not admitted to the runtime".to_string())??;
        Ok(name)
    }

    /// Admit before spawning; scoped manual work never waits in a semaphore queue.
    /// The dispatched snapshot is checked again immediately before execution.
    pub(crate) async fn run_now_scoped(&self, row: CronTaskRow, principal: &str) -> Result<String, String> {
        self.run_now_scoped_mode(row, principal, false).await
    }

    /// Trial runs share manual-run admission; the flag never grants send authority.
    pub(crate) async fn run_now_scoped_mode(&self, row: CronTaskRow, principal: &str, trial: bool) -> Result<String, String> {
        if !trial && self.store.has_routed_source(&row.id).await? {
            return Err("routed Cron requires an authenticated caller and request_id".into());
        }
        if trial { self.validate_mail_trial(&row, principal)?; }
        if self.store.workflow_binding(&row.id).await
            .map_err(|_| "Automation admission unavailable; try again later")?.is_some() {
            return Err("permission denied".into());
        }
        let user = principal.strip_prefix("user:").filter(|u| !u.is_empty())
            .ok_or("Automation user is required")?;
        let admission = self.run_now_admission.admit(user, &row.id, &self.concurrency_gate)?;
        let name = row.name.clone();
        let home = self.home_dir.clone();
        let registry = self.registry.clone();
        let store = self.store.clone();
        let principal = principal.to_string();
        tokio::spawn(async move {
            let _admission = admission;
            MAIL_TRIAL.scope(trial,
                dispatch_cron_task_checked(&home, &store, &registry, &row, &RealAgentInvoker, None, Some(&principal))).await;
        });
        Ok(name)
    }

    fn validate_mail_trial(&self, row: &CronTaskRow, principal: &str) -> Result<(), String> {
        crate::approval::standing_send::matcher::settings(&self.home_dir, Utc::now())?;
        let source = crate::execution_source::cron(row).ok_or("Automation source unavailable")?;
        if !row.enabled || principal != format!("user:{}", source.owner_user_id)
            || !crate::approval::owner_confirm::owner_tool_enabled(&self.home_dir, &row.agent_id, "gmail_send_draft") {
            return Err("Automation mail trial unavailable".into());
        }
        Ok(())
    }

    async fn run_now_legacy(&self, task_id: &str) -> Result<String, String> {
        let row = self
            .store
            .get(task_id)
            .await?
            .ok_or_else(|| format!("找不到排程任務：{task_id}"))?;
        if self.store.has_routed_source(&row.id).await? {
            return Err("routed Cron requires an authenticated caller and request_id".into());
        }
        if row.notify_channel.as_deref() == Some("googlechat") {
            crate::session::routed_takeover::hold_unverified_background(
                &self.home_dir, "cron.launch", "googlechat",
                row.notify_chat_id.as_deref().unwrap_or(""), &row.id,
            );
            return Err("Google Chat Cron has no verified original route; held for review".into());
        }
        // Manual run-now bypasses cron_run_queue and interactive deferral,
        // acquiring a live concurrency slot non-blockingly or failing fast.
        let slot_guard = self
            .concurrency_gate
            .try_acquire()
            .ok_or_else(|| "Automation busy; retry after an active run finishes".to_string())?;
        let name = row.name.clone();
        let home = self.home_dir.clone();
        let registry = self.registry.clone();
        let store = self.store.clone();
        #[cfg(test)]
        let invoker: Arc<dyn AgentInvoker> = self
            .test_manual_invoker
            .clone()
            .unwrap_or_else(|| Arc::new(RealAgentInvoker));
        #[cfg(not(test))]
        let invoker: Arc<dyn AgentInvoker> = Arc::new(RealAgentInvoker);
        tokio::spawn(async move {
            let _slot_guard = slot_guard;
            info!(id = %row.id, name = %row.name, "cron task run-now triggered (manual test execution)");
            dispatch_cron_task(&home, &store, &registry, &row, invoker.as_ref()).await;
        });
        Ok(name)
    }

    /// Reload tasks from the store into memory, preserving `last_run` for
    /// tasks that already existed. Tasks with invalid cron expressions are
    /// logged and dropped.
    async fn reload(&self) {
        let raw_tasks = match self.store.list_enabled().await {
            Ok(rows) => rows,
            Err(e) => {
                warn!("failed to load cron tasks from store: {e}");
                return;
            }
        };

        let mut live = self.tasks.write().await;

        // Preserve in-memory last_run for tasks that already existed so we
        // don't re-fire the same minute after a reload triggered mid-cycle.
        let old_runs: std::collections::HashMap<String, chrono::DateTime<Utc>> = live
            .iter()
            .filter_map(|lt| lt.last_run.map(|lr| (lt.task.id.clone(), lr)))
            .collect();

        let old_slots: std::collections::HashMap<_, _> = live.iter()
            .filter_map(|lt| lt.last_routed_slot.map(|slot| (lt.task.id.clone(), slot))).collect();
        let mut new_live = Vec::with_capacity(raw_tasks.len());
        for task in raw_tasks {
            if !scoped_schedule_admitted(&self.home_dir, &self.store, &task).await { continue; }
            // Typed routines use the durable occurrence cursor in tick_at, not
            // legacy last_run_at (which manual executions also modify).
            match self.store.workflow_binding(&task.id).await {
                Ok(Some(_)) => continue,
                Ok(None) => (),
                Err(error) => { warn!(id=%task.id, "cron binding unavailable: {error}"); continue; }
            }
            match parse_task_schedule(&task) {
                Ok((schedule, cron_tz)) => {
                    // Start from whichever is newer: in-memory cache, or the DB's persisted last_run_at.
                    let db_last_run = task
                        .last_run_at
                        .as_deref()
                        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                        .map(|dt| dt.with_timezone(&Utc));
                    let last_run = match (old_runs.get(&task.id).copied(), db_last_run) {
                        (Some(mem), Some(db)) => Some(mem.max(db)),
                        (Some(mem), None) => Some(mem),
                        (None, db) => db,
                    };
                    let routed = match self.store.has_routed_source(&task.id).await {
                        Ok(bound) => bound,
                        Err(error) => {
                            warn!(id=%task.id, %error, "cron routed schedule state unavailable");
                            continue;
                        }
                    };
                    let last_routed_slot = old_slots.get(&task.id).copied();
                    new_live.push(LiveTask { task, schedule, cron_tz, last_run, routed, last_routed_slot });
                }
                Err(e) => {
                    warn!(id = %task.id, cron = %task.cron, "invalid cron expression: {e}");
                }
            }
        }

        info!(count = new_live.len(), "cron tasks loaded");
        *live = new_live;
    }

    /// Start the scheduler loop. Wakes on a 30-second timer OR on
    /// [`Self::reload_now`] (whichever comes first). On every wake:
    ///   1. reload from the store (cheap)
    ///   2. scan for due tasks and spawn them
    pub async fn run(self: Arc<Self>) {
        // One-shot migration from the legacy JSONL file. Idempotent — if the
        // file is absent or already archived, this is a no-op.
        if let Err(e) = self.store.migrate_from_jsonl(&self.home_dir).await {
            warn!("cron JSONL migration failed: {e}");
        }

        LAST_TICK_UNIX.store(Utc::now().timestamp(), std::sync::atomic::Ordering::Relaxed);
        info!("cron scheduler loop started ({TICK_INTERVAL_SECS}s tick)");
        self.reload().await;

        let _dispatcher_handle = tokio::spawn(Arc::clone(&self).run_dispatcher_loop());

        loop {
            // Wake on timer or on explicit reload request — whichever fires first.
            tokio::select! {
                _ = tokio::time::sleep(std::time::Duration::from_secs(TICK_INTERVAL_SECS)) => {}
                _ = self.reload_notify.notified() => {
                    info!("cron scheduler hot-reload signal received");
                }
            }
            let now = Utc::now();
            LAST_TICK_UNIX.store(now.timestamp(), std::sync::atomic::Ordering::Relaxed);

            self.reload().await;

            // Producer, dispatcher, startup recovery, routed receipt recovery,
            // and scheduled assignments are strictly gated on gateway lock ownership.
            if self.ensure_lock_held_and_recover(now.timestamp()).await {
                if let Err(error) = self.tick_at(now).await {
                    warn!("workflow routine tick refused: {error}");
                }
                if let Some(ctx) = &self.reply_context {
                    let ctx = ctx.clone();
                    let store = self.store.clone();
                    // One bounded recovery loop. Ready rows can be claimed by
                    // the live path too; CAS makes those paths interchangeable.
                    if let Ok(permit) = self.recovery.clone().try_acquire_owned() {
                        tokio::spawn(async move {
                            let _permit = permit;
                            if let Err(error) = routed::recover(&ctx, &store).await {
                                warn!(%error, "cron ready receipt scan failed");
                            }
                        });
                    }
                }

                // Scheduled assignments (`assign_schedule`): due rows become
                // tasks/goals on this same tick (with interactive deferral for
                // plan_first goals inside `assign_schedule::fire::tick`).
                {
                    let home = self.home_dir.clone();
                    let registry = self.registry.clone();
                    tokio::spawn(async move {
                        if let Err(e) = crate::assign_schedule::fire::tick(&home, &registry, now).await {
                            warn!("scheduled assignments tick failed: {e}");
                        }
                    });
                }

                // Enqueue due legacy/routed schedules and pending owner-ask resumes
                // into `cron_run_queue`; `run_dispatcher_loop` handles interactive
                // deferral, anti-starvation, dynamic concurrency, and settlement.
                let _ = self.enqueue_due_tasks_at(now).await;
            }

            // ── WP2.6 P1: scheduler-level daily skill-gap digest ──
            // Rides the existing 30s tick (no new scheduler, mirroring the
            // heartbeat task-board pull precedent). Internally gated: default
            // OFF via `config.toml [skills] gap_digest_enabled`, and a
            // persisted daily cursor makes at most one attempt per 24h.
            {
                let home = self.home_dir.clone();
                tokio::spawn(async move {
                    crate::skill_gap_digest::maybe_send_daily_digest(&home).await;
                });
            }
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct DeliveryOccurrence {
    slot: DateTime<Utc>,
    generation: String,
}

async fn with_routed_launch<T>(launch: Option<routed::Launch>, fire: impl std::future::Future<Output=T>) -> T {
    let fire = Box::pin(fire);
    match launch {
        Some(launch) => routed::LAUNCH.scope(launch, fire).await,
        None => fire.await,
    }
}

/// Stable UTC occurrence independent of the tick's wall-clock timestamp.
/// Coalesce missed slots within the existing one-hour first-fire horizon.
#[cfg(test)]
fn routed_due_slot(
    schedule: &Schedule, zone: Option<chrono_tz::Tz>, last: Option<DateTime<Utc>>,
    created: &str, now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let created = duduclaw_core::parse_created_at_for_slot(created, true)?;
    duduclaw_core::canonical_due_slot(
        schedule,
        zone,
        last,
        created,
        now,
        Some(chrono::Duration::hours(1)),
    )
}

/// Routine timezone and schedule, failing closed on anything unparseable.
fn routine_schedule(task: &CronTaskRow) -> Result<(chrono_tz::Tz, Schedule), String> {
    if task.trigger_kind != "time" {
        return Err("workflow cron requires time trigger".into());
    }
    let timezone: chrono_tz::Tz = task
        .cron_timezone
        .as_deref()
        .ok_or("workflow cron timezone missing")?
        .parse()
        .map_err(|_| "invalid workflow cron timezone")?;
    let schedule: Schedule = normalise_cron(&task.cron)
        .parse()
        .map_err(|_| "invalid workflow cron expression")?;
    Ok((timezone, schedule))
}

/// Hours of missed occurrences a routine may still catch up on (one run).
const ROUTINE_CATCH_UP_HOURS: i64 = 24;
/// Upper bound when counting occurrences given up on, for the skip record.
const ROUTINE_SKIP_COUNT_CAP: u64 = 10_000;

/// Return a canonical UTC occurrence, preserving seconds and DST offsets.
/// The UTC instant differentiates the two occurrences in a repeated local hour.
/// Walks the schedule backwards from `now` (no per-second scan): the cron
/// iterator yields both instants of a repeated local time and none in a gap.
fn latest_routine_slot(
    task: &CronTaskRow,
    cursor: i64,
    now: DateTime<Utc>
) -> Result<Option<DateTime<Utc>>, String> {
    let (timezone, schedule) = routine_schedule(task)?;
    let horizon = now - chrono::Duration::hours(ROUTINE_CATCH_UP_HOURS);
    let cursor = DateTime::<Utc>::from_timestamp(cursor, 0).ok_or("invalid routine cursor")?;
    let now = DateTime::<Utc>::from_timestamp(now.timestamp(), 0).ok_or("invalid routine time")?;
    if cursor >= now { return Ok(None); }
    let start = cursor.max(horizon);
    let probe = (now + chrono::Duration::seconds(1)).with_timezone(&timezone);
    for candidate in schedule.after(&probe).rev() {
        let instant = candidate.with_timezone(&Utc);
        // Ambiguous local times yield their later instant first.
        if instant > now { continue; }
        if instant <= start { return Ok(None); }
        if schedule.includes(instant.with_timezone(&timezone)) { return Ok(Some(instant)); }
    }
    Ok(None)
}

/// Occurrences after `cursor` that fell out of the catch-up window and are
/// given up on: `(from, to, count)` with `to` the window start. `None` when
/// the cursor is inside the window or nothing was scheduled in between.
fn routine_skipped_slots(
    task: &CronTaskRow,
    cursor: i64,
    now: DateTime<Utc>
) -> Result<Option<(i64, i64, u64)>, String> {
    let (timezone, schedule) = routine_schedule(task)?;
    let horizon = DateTime::<Utc>::from_timestamp(now.timestamp(), 0)
        .ok_or("invalid routine time")?
        - chrono::Duration::hours(ROUTINE_CATCH_UP_HOURS);
    let from = DateTime::<Utc>::from_timestamp(cursor, 0).ok_or("invalid routine cursor")?;
    if from >= horizon { return Ok(None); }
    let mut count = 0u64;
    for candidate in schedule.after(&from.with_timezone(&timezone)) {
        if candidate.with_timezone(&Utc) > horizon || count >= ROUTINE_SKIP_COUNT_CAP { break; }
        count += 1;
    }
    Ok((count > 0).then_some((cursor, horizon.timestamp(), count)))
}

/// Server-side trigger validation seam; accepts only exact whole-second slots.
pub(crate) fn routine_slot_matches(expression: &str, timezone: &str, scheduled_at: &str) -> Result<bool, String> {
    let instant = DateTime::parse_from_rfc3339(scheduled_at).map_err(|_| "invalid scheduled slot")?;
    let timezone: chrono_tz::Tz = timezone.parse().map_err(|_| "invalid routine timezone")?;
    let schedule: Schedule = normalise_cron(expression).parse().map_err(|_| "invalid routine schedule")?;
    Ok(instant.timestamp_subsec_nanos() == 0 && schedule.includes(instant.with_timezone(&timezone)))
}

/// Every typed entry point rereads the current cron row and server-owned binding.
/// Authorization/fixed revision/fixtures/policy/skill checks belong to the service.
async fn enqueue_routine_trigger(
    home_dir: &Path, store: &Arc<CronStore>, registry: &Arc<RwLock<AgentRegistry>>, task_id: &str,
    trigger: crate::workflow::Trigger, injected: Option<&crate::workflow::WorkflowService>,
) -> Result<String, String> {
    let task = store.get(task_id).await?.ok_or("workflow cron missing")?;
    if !task.enabled { return Err("workflow cron disabled".into()); }
    if !scoped_schedule_admitted(home_dir, store, &task).await { return Err("Automation schedule refused".into()); }
    // v1.81 P1g: fire-time Personal ownership check.
    if let Some(reason) = cron_fire_time_refusal(home_dir, &task, None).await {
        return Err(reason.into());
    }
    if !cron_principal_allowed(home_dir, store, registry, &task).await {
        return Err("workflow cron principal refused".into());
    }
    cron_autonomy_check(home_dir, registry, &task.agent_id).await?;
    let (activation_id, material_hash) = store.workflow_binding(task_id).await?.ok_or("workflow cron binding missing")?;
    let owned;
    let service = match injected {
        Some(service) => service,
        None => {
            let workflow = Arc::new(crate::workflow::WorkflowStore::open(home_dir)?);
            let broker = Arc::new(crate::approval::ApprovalBroker::open(home_dir)?);
            owned = crate::workflow::WorkflowService::new(
                home_dir.to_path_buf(),
                std::env::current_exe().map_err(|e| e.to_string())?,
                workflow,
                broker
            )?;
            &owned
        }
    };
    let activation = service
        .activation(&activation_id)
        .await?
        .ok_or("workflow activation unavailable")?;
    let cron = activation
        .request
        .cron
        .as_ref()
        .ok_or("workflow routine unavailable")?;
    if task.trigger_kind != "time"
        || activation.material_hash != material_hash
        || cron.cron_id != task.id
        || cron.expression != task.cron
        || task.cron_timezone.as_deref() != Some(cron.timezone.as_str())
        || activation.request.spec.actor != task.agent_id
    {
        return Err("workflow cron immutable binding changed".into());
    }
    if let crate::workflow::Trigger::Scheduled {
        cron_id,
        timezone,
        scheduled_at
    } = &trigger
    {
        if cron_id != &task.id
            || timezone != &cron.timezone
            || !routine_slot_matches(&task.cron, timezone, scheduled_at)?
        {
            return Err("scheduled trigger is not a routine occurrence".into());
        }
    }
    let principal = crate::on_behalf_of::from_stored(
        home_dir, task.on_behalf_of.as_deref(), &task.agent_id, "cron_workflow",
    );
    crate::on_behalf_of::scope_first(principal,
        service.enqueue_trigger(&activation_id, trigger, serde_json::json!({})),
    ).await
}

/// Route a due cron task through its trigger gate (G3), then execute it if the
/// gate passes.
///
/// - `time`      → execute unconditionally (legacy behaviour).
/// - `condition` → run the sandboxed condition script; persist any returned
///   state (≤16 KiB); execute only when the script reports `fire:true`,
///   injecting its `message` into the prompt.
/// - `on_exit`   → run the sandboxed watch command; execute only on exit-0.
///
/// Every gate is fail-closed: a misconfiguration or evaluation failure skips
/// execution and logs, it never fires the task.
async fn dispatch_cron_task(
    home_dir: &std::path::Path,
    store: &Arc<CronStore>,
    registry: &Arc<RwLock<AgentRegistry>>,
    task: &CronTaskRow,
    invoker: &dyn AgentInvoker,
) {
    dispatch_cron_task_with_slot(home_dir,store,registry,task,invoker,None).await;
}
async fn dispatch_cron_task_with_slot(
    home_dir:&std::path::Path,store:&Arc<CronStore>,registry:&Arc<RwLock<AgentRegistry>>,
    task:&CronTaskRow,invoker:&dyn AgentInvoker,slot:Option<String>,
) {
    dispatch_cron_task_checked(home_dir, store, registry, task, invoker, slot, None).await;
}
fn cron_run_source(task: &CronTaskRow) -> Option<crate::execution_source::ExecutionSource> {
    crate::execution_source::cron(task).map(|mut source| {
        source.trial = MAIL_TRIAL.try_with(|trial| *trial).unwrap_or(false);
        source
    })
}

pub(crate) async fn dispatch_cron_task_checked(
    home_dir:&std::path::Path,store:&Arc<CronStore>,registry:&Arc<RwLock<AgentRegistry>>,
    task:&CronTaskRow,invoker:&dyn AgentInvoker,slot:Option<String>, scoped_principal:Option<&str>,
) {
    dispatch_cron_task_inner(home_dir, store, registry, task, invoker, slot, scoped_principal, None).await;
}

async fn dispatch_cron_task_inner(
    home_dir: &Path, store: &Arc<CronStore>, registry: &Arc<RwLock<AgentRegistry>>,
    task: &CronTaskRow, invoker: &dyn AgentInvoker, slot: Option<String>,
    scoped_principal: Option<&str>, delivery_slot: Option<DeliveryOccurrence>,
) {
    // Cached schedules must not run an older prompt without a newly stored origin.
    let mut task = match store.get(&task.id).await {
        Ok(Some(row)) if scoped_principal.is_some()
            && routed::START_REPLY.try_with(|_| ()).is_err()
            && serde_json::to_value(&row).ok() != serde_json::to_value(task).ok() => return,
        // A paused cached occurrence must not run; explicit manual runs may
        // start from a row that was already disabled when the caller read it.
        Ok(Some(row)) if task.enabled && !row.enabled => return,
        Ok(Some(row)) => row,
        Ok(None) => return,
        Err(error) => {
            warn!(id = %task.id, %error, "cron row could not be refreshed before firing");
            return;
        }
    };
    // A continuation retains immutable source identity, but acquires all
    // permissions afresh below. A changed/deleted/disabled record cannot run.
    if let Some(run) = crate::owner_ask::schedule::current_resume() {
        if !crate::owner_ask::schedule::matches_current(&run, &task) { return; }
    } else {
        match crate::owner_ask::schedule::blocked(home_dir, &task.id) {
            Ok(false) => (),
            _ => return,
        }
    }
    if let Some(principal) = scoped_principal {
        if !matches!(store.workflow_binding(&task.id).await, Ok(None)) { return; }
        // Routed launches and trials attest the stored material exactly.
        // The authenticated manual actor is checked separately below.
        if !MAIL_TRIAL.try_with(|trial| *trial).unwrap_or(false)
            && routed::START_REPLY.try_with(|_| ()).is_err()
        {
            task.on_behalf_of = Some(principal.into());
            task.scoped_by_user_id = principal.strip_prefix("user:").map(str::to_string);
        }
    }
    if !scoped_schedule_admitted(home_dir, store, &task).await { return; }
    // v1.81 P1g: fire-time Personal ownership check (covers rows created
    // before the upgrade and ownership changes since).
    if let Some(reason) = cron_fire_time_refusal(home_dir, &task, scoped_principal).await {
        warn!(id = %task.id, "cron fire refused: Personal employee not handed over by its owner");
        let _ = store.record_run(&task.id, false, Some(reason)).await;
        queue_dispatch::record_queue_outcome(
            crate::cron_store::QueueRunStatus::Failed,
            None,
            Some(reason.to_string()),
        );
        return;
    }
    // Dashboard-created or manually run work must retain a current direct Operator binding.
    if task.created_by_user_id.is_some() || task.scoped_by_user_id.is_some() || scoped_principal.is_some() {
        let Some(user) = scoped_principal.and_then(|p| p.strip_prefix("user:"))
            .or(task.scoped_by_user_id.as_deref()).or(task.created_by_user_id.as_deref()) else { return };
        let Ok(ctx) = crate::review_evidence::audience::trusted_dashboard_principal(home_dir, user) else { return };
        if !ctx.has_agent_access(&task.agent_id, duduclaw_auth::AccessLevel::Operator) { return; }
    }
    let principal = crate::on_behalf_of::from_stored(
        home_dir, task.on_behalf_of.as_deref(), &task.agent_id, "cron_task",
    );
    // Bind the legacy alias to the same concrete employee the runner resolves.
    // Pass that ID onward so a later registry main-role change cannot retarget
    // a fire after its autonomy check.
    let mut effective_task = task.clone();
    match cron_autonomy_check(home_dir, registry, &task.agent_id).await {
        Ok(agent) => effective_task.agent_id = agent,
        Err(reason) => {
            let is_refusal = crate::entry_gate::background_refusal_code(&reason).is_some();
            let recorded = if is_refusal {
                queue_dispatch::record_queue_outcome(
                    crate::cron_store::QueueRunStatus::Failed,
                    None,
                    Some(reason.clone()),
                );
                store.record_run(&task.id, false, Some(&reason)).await
            } else { store.record_autonomy_skip(&task.id, &reason).await };
            if let Err(error) = recorded {
                warn!(id = %task.id, %error, "cron autonomy skip could not be recorded");
            }
            return;
        }
    }
    let material = crate::isolation_background::material::cron(&task);
    let execution_source = cron_run_source(&effective_task);
    crate::execution_source::scope(&effective_task.agent_id, execution_source,
    crate::on_behalf_of::scope_first(principal, crate::isolation_background::scope_record(
        home_dir, "cron", &effective_task.id, &effective_task.agent_id,
        effective_task.on_behalf_of.as_deref(), &material, crate::autonomous_runtime::scope(
        home_dir, &effective_task.agent_id, &[],
        dispatch_effective_cron_task(
            home_dir, store, registry, &effective_task, invoker, slot, delivery_slot.as_ref(),
        ),
    )))).await;
}

async fn dispatch_effective_cron_task(
    home_dir: &Path, store: &Arc<CronStore>, registry: &Arc<RwLock<AgentRegistry>>,
    task: &CronTaskRow, invoker: &dyn AgentInvoker, slot: Option<String>,
    delivery_slot: Option<&DeliveryOccurrence>,
) {
    if crate::isolation_background::approval_pending() {
        let _ = store.record_autonomy_skip(&task.id, "背景工作正在等候管理員核准。").await;
        return;
    }
    if let Some(reason) = crate::isolation_background::refusal_reason() {
        let _ = store.record_autonomy_skip(&task.id, reason).await;
        return;
    }
    if !cron_principal_allowed(home_dir, store, registry, task).await {
        return;
    }
    // Check the initiating caller as well as the effective target before
    // trigger evaluation or runtime setup; final transport admission remains.
    if let Err(reason) = crate::autonomous_runtime::check_current().await {
        if let Err(error) = store.record_autonomy_skip(&task.id, &reason).await {
            warn!(id = %task.id, %error, "cron caller autonomy skip could not be recorded");
        }
        return;
    }
    match store.workflow_binding(&task.id).await {
        Ok(Some((activation_id,material_hash))) => {
            let _ = (activation_id, material_hash);
            let trigger = match slot {
                Some(scheduled_at) => crate::workflow::Trigger::Scheduled {
                    cron_id: task.id.clone(),
                    timezone: task.cron_timezone.clone().unwrap_or_default(),
                    scheduled_at
                },
                // A manual workflow run needs the caller's request id
                // (`run_now_with_request_id`); never invent one here.
                None => {
                    let _ = store
                        .record_run(&task.id, false, Some(WORKFLOW_MANUAL_REQUEST_ID_REQUIRED))
                        .await;
                    queue_dispatch::record_queue_outcome(
                        crate::cron_store::QueueRunStatus::Failed,
                        None,
                        Some(WORKFLOW_MANUAL_REQUEST_ID_REQUIRED.to_string()),
                    );
                    return;
                }
            };
            let outcome = enqueue_routine_trigger(home_dir, store, registry, &task.id, trigger, None).await;
            // An enqueue is not an execution receipt. Never record success here.
            if let Err(error) = outcome {
                warn!(id=%task.id,"workflow cron enqueue refused: {error}");
                let _ = store.record_run(&task.id, false, Some(&error)).await;
                queue_dispatch::record_queue_outcome(
                    crate::cron_store::QueueRunStatus::Failed,
                    None,
                    Some(error),
                );
            }
            return;
        },
        Ok(None)=>(),
        Err(error)=>{
            warn!(id=%task.id,"workflow cron binding unreadable: {error}");
            // Unreadable binding: refuse visibly, never fall back to the
            // legacy prompt path.
            let msg = format!("workflow cron binding unreadable: {error}");
            let _ = store.record_run(&task.id, false, Some(&msg)).await;
            queue_dispatch::record_queue_outcome(
                crate::cron_store::QueueRunStatus::Failed,
                None,
                Some(msg),
            );
            return;
        },
    }
    // ── P3 runaway guard: cross-process circuit breaker on the cron feedback
    //    path (paper 2607.01641). A misconfigured cron (e.g. `* * * * *` that
    //    re-arms faster than the task completes) or a cron→delegate→cron cycle
    //    is bounded per target agent. Tripped ⇒ skip this fire and log
    //    (fail-visible), never silently; the breaker self-closes after cooldown.
    {
        let cfg = duduclaw_core::DispatchGuardConfig::from_home(home_dir);
        let decision = duduclaw_core::dispatch_guard_check(home_dir, "cron", &task.agent_id, &cfg);
        if let duduclaw_core::DispatchGuardDecision::Trip {
            reason,
            retry_after_secs,
        } = decision
        {
            warn!(
                id = %task.id,
                name = %task.name,
                agent = %task.agent_id,
                retry_after_secs,
                "cron 派工斷路器跳閘,跳過本次觸發(防失控迴圈):{reason}"
            );
            return;
        }
    }

    let occurrence = match routed::begin(home_dir, store, task).await {
        Ok(routed::Admission::Claimed(launch, occurrence)) => Some((launch, occurrence)),
        Ok(routed::Admission::Legacy) => None,
        Ok(routed::Admission::AlreadyRecorded) => {
            routed::finish_admission(Err("this Cron request was already recorded".into()));
            return;
        }
        Err(error) => {
            routed::finish_admission(Err(error.clone()));
            crate::session::routed_takeover::hold_unverified_background(
                home_dir, "cron.launch", task.notify_channel.as_deref().unwrap_or(""),
                task.notify_chat_id.as_deref().unwrap_or(""), &task.id,
            );
            warn!(id=%task.id, %error, "cron routed launch withheld");
            queue_dispatch::record_queue_outcome(
                crate::cron_store::QueueRunStatus::Failed,
                None,
                Some(error),
            );
            return;
        }
    };
    routed::ACTIVE.scope(
        occurrence.clone(),
        Box::pin(evaluate_cron_trigger(home_dir, store, registry, task, invoker, delivery_slot)),
    ).await;
    if let Some((_, occurrence)) = occurrence {
        occurrence.seal_unstaged(home_dir).await;
    }
}

async fn evaluate_cron_trigger(
    home_dir: &Path, store: &Arc<CronStore>, registry: &Arc<RwLock<AgentRegistry>>,
    task: &CronTaskRow, invoker: &dyn AgentInvoker, delivery_slot: Option<&DeliveryOccurrence>,
) {
    use crate::condition_eval::{TriggerKind, evaluate_condition, evaluate_on_exit};
    if crate::owner_ask::schedule::current_resume().is_some() {
        execute_cron_task(home_dir, store, registry, task, None, invoker, None).await;
        return;
    }
    match TriggerKind::from_db(&task.trigger_kind) {
        TriggerKind::Time => {
            execute_cron_task(home_dir, store, registry, task, None, invoker, delivery_slot).await;
        }
        TriggerKind::Condition => {
            let script = match task.condition_script.as_deref() {
                Some(s) if !s.trim().is_empty() => s,
                _ => {
                    warn!(
                        id = %task.id,
                        name = %task.name,
                        "condition trigger 缺少 condition_script（fail-closed，跳過）"
                    );
                    return;
                }
            };

            let outcome = evaluate_condition(script, task.condition_state.as_deref()).await;

            // Persist any new state regardless of the fire decision — a script
            // may advance its cursor while choosing not to fire. Oversize state
            // was already rejected by the parser (fail-closed); this writeback
            // is best-effort and never blocks the fire decision.
            if let Some(ref new_state) = outcome.new_state {
                if let Err(e) = store
                    .update_condition_state(&task.id, Some(new_state))
                    .await
                {
                    warn!(id = %task.id, "condition state 回寫失敗（略過）：{e}");
                }
            }

            if outcome.fire {
                info!(id = %task.id, name = %task.name, "condition trigger 觸發，執行任務");
                execute_cron_task(
                    home_dir,
                    store,
                    registry,
                    task,
                    outcome.message.as_deref(),
                    invoker,
                    None,
                )
                .await;
            } else {
                info!(id = %task.id, name = %task.name, "condition trigger 評估未觸發（跳過）");
                queue_dispatch::record_queue_outcome(
                    crate::cron_store::QueueRunStatus::Completed,
                    Some(crate::cron_store::QueueRunSubstatus::SkippedCondition),
                    None,
                );
            }
        }
        TriggerKind::OnExit => {
            let watch = match task.watch_command.as_deref() {
                Some(s) if !s.trim().is_empty() => s,
                _ => {
                    warn!(
                        id = %task.id,
                        name = %task.name,
                        "on_exit trigger 缺少 watch_command（fail-closed，跳過）"
                    );
                    return;
                }
            };

            if evaluate_on_exit(watch).await {
                info!(id = %task.id, name = %task.name, "on_exit trigger 觸發（監看指令退出 0），執行任務");
                execute_cron_task(home_dir, store, registry, task, None, invoker, None).await;
            } else {
                info!(id = %task.id, name = %task.name, "on_exit trigger 未觸發（跳過）");
                queue_dispatch::record_queue_outcome(
                    crate::cron_store::QueueRunStatus::Completed,
                    Some(crate::cron_store::QueueRunSubstatus::SkippedCondition),
                    None,
                );
            }
        }
    }
}

/// Execute a cron task by calling the Claude CLI for the target agent, then
/// persist the run outcome to the store.
///
/// `trigger_message` (G3) is optional context from a `condition` script's
/// `message` field; when present it is appended to the prompt so the agent
/// sees why the task fired.
async fn cron_autonomy_check(home: &Path, registry: &Arc<RwLock<AgentRegistry>>, agent: &str) -> Result<String, String> {
    let effective = if agent == "default" {
        registry.read().await.main_agent()
            .map(|agent| agent.config.agent.name.clone())
            .ok_or_else(|| "autonomy paused: default employee unavailable".to_string())?
    } else {
        agent.to_string()
    };
    crate::entry_gate::check_task_assignee(home, &effective)
        .map_err(|refusal| crate::entry_gate::background_refusal(&refusal))?;
    autonomy_gate::check(home, &effective, AutonomyPath::Cron)
        .map_err(|pause| {
            let reason = format!("autonomy paused: {pause}");
            let _ = crate::autonomous_runtime::pause_refusal(pause);
            reason
        })?;
    Ok(effective)
}

/// A skipped due fire is a durable scheduler outcome, including after a
/// condition script finished while the operator paused this employee.
async fn record_autonomy_skip(home: &Path, store: &CronStore, task: &CronTaskRow) -> bool {
    let Err(pause) = autonomy_gate::check(home, &task.agent_id, AutonomyPath::Cron) else {
        return false;
    };
    let reason = format!("autonomy paused: {pause}");
    let _ = crate::autonomous_runtime::pause_refusal(pause);
    if let Err(error) = store.record_autonomy_skip(&task.id, &reason).await {
        warn!(id = %task.id, %error, "cron autonomy skip could not be recorded");
    }
    true
}

/// Recheck live roles/accounts at fire time, including a manual initiator and
/// the stored origin. A changed target is paused, never detached as background.
async fn cron_principal_allowed(
    home: &Path, store: &CronStore, registry: &Arc<RwLock<AgentRegistry>>, task: &CronTaskRow,
) -> bool {
    let current = crate::on_behalf_of::current();
    let registry = registry.read().await;
    // Only a verified live Admin may retain the human-origin host exception.
    // In particular, unmapped principals are not Admins even though the
    // main-agent restriction allows them under its separate policy.
    let human_requires_host_target = [current.as_deref(), task.on_behalf_of.as_deref()]
        .into_iter().flatten().any(|principal| {
            !matches!(crate::on_behalf_of::PrincipalState::from_wire(Some(principal)),
                crate::on_behalf_of::PrincipalState::Human(duduclaw_core::HumanPrincipal::User(_)))
                || !matches!(crate::on_behalf_of::access::requires_main_restriction(home, Some(principal)), Ok(false))
        });
    if (task.created_by_user_id.is_some() || task.scoped_by_user_id.is_some() || human_requires_host_target)
        && !scoped_cron_target_allowed(&registry, &task.agent_id) {
        warn!(count = 1u64, "cron host target refused; execution skipped");
        let reason = "Employee automation refused: target unavailable or task sandbox enabled";
        if store.set_enabled(&task.id, false).await.is_err() {
            warn!(count = 1u64, "cron sandbox refusal could not pause task");
        }
        if store.record_autonomy_skip(&task.id, reason).await.is_err() {
            warn!(count = 1u64, "cron sandbox refusal could not be recorded");
        }
        return false;
    }
    for principal in [current.as_deref(), task.on_behalf_of.as_deref()] {
        let result = match crate::on_behalf_of::access::requires_main_restriction(home, principal) {
            Ok(false) => Ok(()),
            Ok(true) => {
                let agent = if task.agent_id == "default" {
                    registry.main_agent()
                } else {
                    registry.get(&task.agent_id)
                };
                match agent {
                    Some(agent) => crate::on_behalf_of::access::check_loaded_main_target(home, principal, agent).await,
                    None => Err("cron target unavailable".to_string()),
                }
            }
            Err(error) => Err(error),
        };
        if let Err(reason) = result {
            if let Err(error) = store.set_enabled(&task.id, false).await {
                warn!(id = %task.id, %error, "cron principal refusal could not pause task");
            }
            if let Err(error) = store.record_autonomy_skip(&task.id, &reason).await {
                warn!(id = %task.id, %error, "cron principal refusal could not be recorded");
            }
            return false;
        }
    }
    true
}

async fn execute_cron_task(
    home_dir: &std::path::Path,
    store: &Arc<CronStore>,
    registry: &Arc<RwLock<AgentRegistry>>,
    task: &CronTaskRow,
    trigger_message: Option<&str>,
    invoker: &dyn AgentInvoker,
    delivery_slot: Option<&DeliveryOccurrence>,
) {
    let mut resolved_task = task.clone();
    resolved_task.agent_id = match crate::recipient_guard::scheduled_agent(registry, &task.agent_id).await {
        Ok(agent) => agent,
        Err(error) => {
            warn!(id = %task.id, %error, "cron recipient identity unavailable");
            if let Err(record_error) = store.record_run(&task.id, false, Some(&error)).await {
                warn!(id = %task.id, %record_error, "failed to record cron identity failure");
            }
            queue_dispatch::record_queue_outcome(
                crate::cron_store::QueueRunStatus::Failed,
                None,
                Some(error),
            );
            return;
        }
    };
    let task = &resolved_task;
    if !cron_principal_allowed(home_dir, store, registry, task).await {
        return;
    }
    if record_autonomy_skip(home_dir, store, task).await {
        return;
    }
    // RFC-23 `[redaction.sources] cron_context` (v1.68.0): the trigger
    // context a condition script produced is data, like a tool result, and
    // is redacted before it reaches the model (default mode `on`). The task
    // text itself is the operator's instruction and is left as written.
    // Fail closed: a redaction error skips this run.
    let redaction = crate::redaction_sources::current(home_dir);
    let redaction_session = routed::current_execution().map(|identity| identity.session)
        .unwrap_or_else(|| format!("cron:{}", task.id));
    let prompt_result: Result<String, String> = match trigger_message {
        Some(m) if !m.trim().is_empty() => crate::redaction_sources::redact_text(
            &redaction,
            &task.agent_id,
            Some(&redaction_session),
            m,
            &duduclaw_redaction::Source::CronContext,
        )
        .map(|m| {
            format!(
                "[Scheduled Task: {}] {}\n\n[Trigger context] {}",
                task.name, task.task, m
            )
        }),
        _ => Ok(format!("[Scheduled Task: {}] {}", task.name, task.task)),
    };

    let prompt_result = if let Some(run) = crate::owner_ask::schedule::current_resume() {
        crate::owner_ask::schedule::resume_prompt(home_dir, &run)
    } else { prompt_result };

    // Wrap cron execution in DELEGATION_ENV scope so the Claude CLI subprocess
    // receives delegation context. Cron tasks start at depth 0 with origin="cron".
    let mut delegation_env = std::collections::HashMap::new();
    delegation_env.insert(
        duduclaw_core::ENV_DELEGATION_DEPTH.to_string(),
        "0".to_string(),
    );
    delegation_env.insert(
        duduclaw_core::ENV_DELEGATION_ORIGIN.to_string(),
        "cron".to_string(),
    );
    delegation_env.insert(
        duduclaw_core::ENV_DELEGATION_SENDER.to_string(),
        task.agent_id.clone(),
    );

    // Record dispatch time *before* the CLI call — this is the lower
    // bound for action-claim verification below.
    let dispatch_start_time = chrono::Utc::now().to_rfc3339();

    // v1.8.25: when the task has a notify_channel target, scope REPLY_CHANNEL
    // around the dispatch so that any `send_to_agent` the cron agent makes
    // inherits the channel context. Without this, nested delegations from
    // cron (e.g. a daily-report agent calling send_to_agent("agnes", …))
    // registered no delegation_callback — their replies landed in
    // message_queue.response and were silently dropped at
    // `forward_delegation_response`'s no-callback branch. The cron agent's
    // own top-level response still goes through `deliver_cron_result`
    // (a direct channel POST) as before — this scope only affects nested
    // sub-agent replies.
    // Routed Cron can only publish through its persisted occurrence.
    let routed_notification = task.notify_channel.as_deref()
        .is_some_and(crate::session::routed_takeover::is_routed_channel);
    let reply_channel_override = (!routed_notification).then(|| cron_reply_channel_string(task)).flatten();

    // Best-effort typing indicator on the notify target for the duration
    // of the CLI call — cron tasks can run for minutes with no visible
    // sign of life otherwise. Cosmetic only: any resolution failure
    // (no notify target, non-Telegram channel, missing token) yields
    // `None` and does not affect dispatch.
    let typing_guard = if routed_notification {
        None
    } else {
        build_cron_typing_guard(home_dir, task).await
    };

    if record_autonomy_skip(home_dir, store, task).await {
        return;
    }
    if !cron_principal_allowed(home_dir, store, registry, task).await { return; }
    // Re-read the effective record immediately before entering the runtime.
    // The record scope above still performs its own current authorization check.
    if let Some(run) = crate::owner_ask::schedule::current_resume() {
        if !store.get(&task.id).await.ok().flatten().as_ref()
            .is_some_and(|row| crate::owner_ask::schedule::matches_current(&run, row)) { return; }
    }
    if !routed::before_model(home_dir, store).await { return; }
    let attempt = match &prompt_result {
        Ok(prompt) => match crate::owner_ask::schedule::start(home_dir, task, prompt) {
            Ok(attempt) => attempt,
            Err(error) => {
                warn!(%error, "cron attempt persistence refused");
                return;
            }
        },
        Err(_) => None,
    };
    let dispatch_fut = crate::claude_runner::DELEGATION_ENV.scope(delegation_env, async {
        match prompt_result {
            Ok(prompt) => {
                if !routed::before_model(home_dir, store).await {
                    let error = "cron launch authorization changed before runtime entry";
                    routed::finish_admission(Err(error.into()));
                    return Err(error.into());
                }
                if !routed::finish_admission(Ok(())) {
                    return Err("cron caller disconnected before runtime entry".into());
                }
                invoker
                    .invoke(home_dir, registry, &task.agent_id, &prompt)
                    .await
            }
            Err(e) => Err(format!("cron context withheld: {e}")),
        }
    });
    let result = match reply_channel_override {
        Some(rc) => {
            crate::claude_runner::REPLY_CHANNEL
                .scope(rc, dispatch_fut)
                .await
        }
        None => dispatch_fut.await,
    };
    drop(typing_guard);

    if let Some(attempt) = attempt {
        match crate::owner_ask::schedule::finish(home_dir, &attempt,
            result.as_ref().map(String::as_str).unwrap_or("本次執行在等待回答時結束。")) {
            Ok(Some(ask)) => {
                if let Err(error) = store.record_awaiting_reply(&task.id).await {
                    warn!(%error, "cron awaiting-reply marker failed");
                    return;
                }
                queue_dispatch::record_queue_outcome(
                    crate::cron_store::QueueRunStatus::Completed,
                    Some(crate::cron_store::QueueRunSubstatus::AwaitingReply),
                    None,
                );
                // Only the question is delivered. Partial task output remains
                // in prior_attempt and must not be reported as completed work.
                if let Err(error) = deliver_schedule_question(home_dir, registry, task, &ask).await {
                    warn!(%error, "cron owner question delivery failed");
                }
                return;
            }
            Ok(None) => (),
            Err(error) => {
                warn!(%error, "cron attempt could not be sealed; withholding result");
                return;
            }
        }
    }

    match result {
        Ok(response) => {
            info!(
                id = %task.id,
                name = %task.name,
                response_len = response.len(),
                "cron task completed"
            );

            // ── Channel delivery (v1.8.22, issue #15) ───────────
            // Previously cron results stayed in the DB and the user had to
            // poll the dashboard to see them. When the task row carries a
            // notify_* target, forward the response to that channel so
            // Discord/Telegram/LINE/Slack users receive it automatically.
            let mut delivery_outcome = None;
            if task.has_notify_target() {
                // Tokens minted for the trigger context go back to their
                // real values for the operator's own channel.
                let delivery = match routed::stage_and_deliver(store, &task.name, &response).await {
                    Some(Ok(routed::Delivery::Sent)) => Ok(()),
                    Some(Ok(routed::Delivery::Pending)) => Err(CronDeliveryError::Failed("cron route receipt pending".into())),
                    Some(Ok(routed::Delivery::Review)) => Err(CronDeliveryError::Failed("cron route result requires review".into())),
                    Some(Err(error)) => Err(CronDeliveryError::Failed(error)),
                    None => {
                        let delivered = crate::redaction_sources::restore_for_user(
                            redaction.manager().ok().flatten(), &task.agent_id, Some(&redaction_session), response.clone(),
                        );
                        deliver_cron_message(home_dir, task, &delivered, Some(registry), None, delivery_slot).await
                    },
                };
                delivery_outcome = Some(match &delivery {
                    Err(CronDeliveryError::AlreadyClaimed) => return,
                    Ok(()) => crate::cron_store::DeliveryOutcome::Delivered,
                    // H2: a refused turn origin is recorded with its closed
                    // reason; nothing was sent anywhere else.
                    Err(CronDeliveryError::Refused(denial)) =>
                        crate::cron_store::DeliveryOutcome::Refused(denial.code()),
                    Err(CronDeliveryError::Failed(_)) => crate::cron_store::DeliveryOutcome::Failed,
                });
                if let Err(e) = delivery {
                    warn!(
                        id = %task.id,
                        name = %task.name,
                        channel = task.notify_channel.as_deref().unwrap_or(""),
                        failure_kind = "cron_delivery",
                        "cron notification delivery failed: {e}"
                    );
                }
            }

            // ── Action-claim verifier (shadow mode) ─────────────
            // Same logic as channel_reply.rs: scan the response text
            // for factual assertions and cross-reference against the
            // MCP tool-call audit log. Cron tasks are particularly
            // vulnerable because (a) no user sees the reply in real
            // time, so fabrications go unchallenged longer, and
            // (b) the current success criterion is just "exit code
            // = 0", which a fabricating agent always satisfies.
            //
            // Shadow mode: log + audit, do not flip record_run to
            // failure. Enforce mode can be enabled later by setting
            // `last_status = "partial"` when hallucinations > 0.
            // The old verifier looks up evidence by employee and time.
            // An occurrence must not use another route's tool calls as evidence.
            let hallucinations = if routed::current_execution().is_some() {
                Vec::new()
            } else {
                duduclaw_security::action_claim_verifier::detect_hallucinations(
                    home_dir, &task.agent_id, &response, &dispatch_start_time,
                )
            };
            if !hallucinations.is_empty() {
                warn!(
                    id = %task.id,
                    name = %task.name,
                    agent = %task.agent_id,
                    count = hallucinations.len(),
                    "🚨 cron task produced {} ungrounded claim(s) (shadow mode)",
                    hallucinations.len()
                );
                for h in &hallucinations {
                    if let duduclaw_security::action_claim_verifier::VerifyResult::Hallucination {
                        claim,
                        reason,
                    } = h
                    {
                        warn!(
                            id = %task.id,
                            claim_type = ?claim.claim_type,
                            target = %claim.target_id,
                            matched_text = %claim.matched_text,
                            reason = %reason,
                            "cron ungrounded claim"
                        );
                        duduclaw_security::audit::log_tool_hallucination(
                            home_dir,
                            &task.agent_id,
                            &claim.matched_text,
                            claim.claim_type.expected_tool(),
                        );
                        // C1 producer 甲 companion — see `security_autopilot.rs`.
                        crate::security_autopilot::emit_tool_hallucination(&task.agent_id);
                    }
                }
            }

            if let Err(e) = store.record_run_with_delivery(&task.id, true, None, delivery_outcome).await {
                warn!(id = %task.id, "failed to record successful run: {e}");
            }
            queue_dispatch::record_queue_outcome(
                crate::cron_store::QueueRunStatus::Completed,
                Some(crate::cron_store::QueueRunSubstatus::Ok),
                None,
            );
        }
        Err(e) => {
            warn!(id = %task.id, name = %task.name, "cron task failed: {e}");
            if let Err(re) = store.record_run(&task.id, false, Some(&e)).await {
                warn!(id = %task.id, "failed to record failed run: {re}");
            }
            queue_dispatch::record_queue_outcome(
                crate::cron_store::QueueRunStatus::Failed,
                None,
                Some(e),
            );
        }
    }
}

/// Shared by the injected scheduler tests. Production uses queued per-run
/// resumption (`enqueue_owner_ask_resumes` + `execute_claimed_owner_ask_resume`).
#[cfg(test)]
async fn resume_owner_asks(home: &Path, store: &Arc<CronStore>, registry: &Arc<RwLock<AgentRegistry>>,
    invoker: &dyn AgentInvoker) -> Result<(), String> {
    use crate::owner_ask::schedule;
    for run in schedule::active_runs(home)? {
        let row = store.get(&run.schedule_id).await?;
        let Some(row) = row.filter(|row| schedule::matches_current(&run, row)) else {
            schedule::cancel(home, &run)?;
            continue;
        };
        if !schedule::claim(home, &run)? { continue; }
        // Reenter the complete dispatch rail: live principal + Operator binding,
        // scoped schedule, ownership, autonomy, workflow binding, record approval,
        // and runtime gates. Never restore an ActionGrant from the earlier run.
        crate::owner_ask::schedule::RESUMING.scope(run.clone(), MAIL_TRIAL.scope(run.source.trial,
            dispatch_cron_task_checked(home, store, registry, &row, invoker, None, None))).await;
        if schedule::remains_claimed(home, &run)? {
            schedule::cancel(home, &run)?;
            store.record_autonomy_skip(&row.id, "回答已收到，但目前排程權限或執行條件不允許接續。").await?;
        }
    }
    Ok(())
}

async fn deliver_schedule_question(home: &Path, registry: &Arc<RwLock<AgentRegistry>>,
    task: &CronTaskRow, ask: &crate::owner_ask::store::Ask) -> Result<(), String> {
    let _ = (registry, task);
    crate::owner_ask::channel::deliver(home, ask).await.map(|_| ())
}

/// Deliver a successful cron task's response text to the configured
/// notification channel. Resolves the bot token via the same cascade used
/// by channel_reply / dispatcher (per-agent token first, then global
/// `config.toml [channels]`), then calls the unified `ChannelSender`.
///
/// External results are chunked within the channel limit without truncation.
/// WebChat keeps its separate bounded history delivery policy.
#[cfg(test)]
#[cfg(test)]
async fn deliver_cron_result(home_dir: &Path, task: &CronTaskRow, response: &str) -> Result<(), CronDeliveryError> {
    deliver_cron_message(home_dir, task, response, None, None, None).await
}

async fn deliver_cron_message(
    home_dir: &Path, task: &CronTaskRow, response: &str,
    registry: Option<&Arc<RwLock<AgentRegistry>>>, question: Option<&crate::owner_ask::store::Ask>,
    delivery_slot: Option<&DeliveryOccurrence>,
) -> Result<(), CronDeliveryError> {
    let channel = task
        .notify_channel
        .as_deref()
        .ok_or_else(|| "notify_channel missing".to_string())?;
    let chat_id = task
        .notify_chat_id
        .as_deref()
        .ok_or_else(|| "notify_chat_id missing".to_string())?;

    // RM-124: a schedule created from a WebChat conversation reports back
    // into that conversation's history. No bot token / sender is involved;
    // the ownership re-check replaces the external-recipient policy.
    if channel == crate::scheduled_webchat::CHANNEL {
        return deliver_cron_result_webchat(home_dir, task, chat_id, response, question).await;
    }

    // Discord threads are addressed as the channel_id — forwarding routes
    // a message to the thread by using the thread id as chat_id.
    let effective_chat_id = match (channel, task.notify_thread_id.as_deref()) {
        ("discord", Some(tid)) if !tid.is_empty() => tid.to_string(),
        _ => chat_id.to_string(),
    };

    // W3-1 D5: a scheduled result must not land in a conversation a human is
    // running. Dropped rather than deferred: a routine's output is tied to the
    // moment it ran (「今天的待辦」at 09:00), and the next occurrence supersedes
    // it — replaying stale routine output an hour later is noise, not recovery.
    // The run itself already recorded its result, so nothing is lost.
    if crate::session::routed_takeover::hold_unverified_background(
        home_dir, "cron.deliver", channel, &effective_chat_id, &task.id,
    ) {
        return Err(crate::session::routed_takeover::BACKGROUND_REVIEW.into());
    }

    // WeCom / DingTalk have no single `<channel>_bot_token` — their senders
    // resolve corp/app credentials from global config at send time, so a
    // token-cascade miss must not block delivery. We only verify the channel
    // section is genuinely configured so a missing setup still fails with a
    // clear error instead of a cryptic send failure.
    let token = if crate::channel_sender::sender_self_configures(channel) {
        let marker = crate::channel_sender::self_config_marker_field(channel)
            .expect("self-configuring channel must declare a marker field");
        let present = if channel == "googlechat" {
            crate::agent_channels::gchat_spaces::has_sending_app(home_dir, task.notify_sender.as_deref(), chat_id).await
        } else {
            crate::config_crypto::read_encrypted_config_field(home_dir, "channels", marker)
                .await.map(|v| !v.is_empty()).unwrap_or(false)
        };
        if !present {
            return Err(format!(
                "channel {channel} is not configured (missing `{marker}` in config.toml [channels])"
            ).into());
        }
        String::new() // factory-built {channel} sender ignores the token
    } else {
        let token = resolve_channel_token(home_dir, &task.agent_id, channel).await;
        if token.is_empty() {
            return Err(format!(
                "no bot token configured for channel {channel} (tried agent {} and global config)",
                task.agent_id
            ).into());
        }
        token
    };

    let body = format!("⏰ [{}] {}", task.name, response);

    let mut recipients = vec![duduclaw_core::recipient_policy::channel_recipient(channel, chat_id)
        .unwrap_or_default()];
    if channel == "discord" && effective_chat_id != chat_id {
        recipients.push(duduclaw_core::recipient_policy::channel_recipient("discord", &effective_chat_id)
            .unwrap_or_default());
    }
    // H2: the stored turn origin is re-proved against live account, binding
    // and conversation state before the policy may treat it as the source.
    let stored = crate::recipient_guard::StoredOrigin {
        recipient: task.notify_origin.as_deref(),
        proof: task.notify_origin_proof.as_deref(),
    };
    if let Err(refusal) = crate::recipient_guard::admit_scheduled_from_origin(home_dir, &task.agent_id, stored, &recipients,
        serde_json::json!({"task_id": task.id, "channel": channel, "chat_id": chat_id,
            "thread_id": task.notify_thread_id, "text": body})).await
    {
        if let crate::recipient_guard::ScheduledRefusal::Origin(denial) = &refusal {
            crate::recipient_guard::origin::audit_refusal(home_dir, &task.agent_id, "cron", &task.id, *denial);
        }
        return Err(refusal.into());
    }

    let sender = if channel == "googlechat" {
        crate::product_policy::require_channel(home_dir, channel)?;
        crate::channel_sender::create_googlechat_sender_for(
            home_dir.to_path_buf(), effective_chat_id.clone(), String::new(), task.notify_sender.clone(),
        )
    } else {
        let target = crate::channel_sender::ChannelTarget {
            channel_type: channel.to_string(),
            chat_id: effective_chat_id.clone(),
            token: token.clone(),
            extra_id: None,
        };
        // `reqwest::Client` is cheap to construct for a per-task send; the
        // cron pipeline fires at most once per minute per task so we don't
        // need a shared pool.
        let http = reqwest::Client::new();
        crate::channel_sender::create_sender_for_home(home_dir, &target, http)
    };
    let sender_agent = Box::pin(crate::conversation_ledger::delivery::sender_agent(
        home_dir, channel, &effective_chat_id,
        if channel == "googlechat" { task.notify_sender.as_deref() } else { None },
        Some(&task.agent_id),
    )).await;
    let landing = {
        let registry = match registry { Some(registry) => Some(registry.read().await), None => None };
        Box::pin(crate::conversation_ledger::resolve_landing(home_dir, channel, &effective_chat_id,
            if channel == "telegram" { task.notify_thread_id.as_deref() } else { None },
            sender_agent.as_deref(), &task.agent_id,
            registry.as_deref())).await.ok()
    };
    let body = if question.is_some() { response.to_owned() }
        else { prepare_cron_message(home_dir, task, response, sender.as_ref()).await };
    Box::pin(crate::conversation_ledger::delivery::record_delivery(home_dir, landing.as_ref(), channel,
        if question.is_some() { crate::session_notice::NoticeKind::OwnerQuestion }
            else { crate::session_notice::NoticeKind::ScheduledResult }, "cron", &task.name, async {
            if channel == "telegram" {
                crate::product_policy::require_channel(home_dir, channel).map_err(CronDeliveryError::Failed)?;
                let prefix = format!("⏰ [{}] ", task.name);
                use crate::autopilot_store::delivery_failures;
                let thread = task.notify_thread_id.as_deref().map(str::parse).transpose()
                    .map_err(|_| CronDeliveryError::Failed("invalid Telegram thread id".into()))?;
                let claim = if let Some(occurrence) = delivery_slot.filter(|occurrence|
                    delivery_failure_generation(task).as_deref() == Some(occurrence.generation.as_str()))
                {
                    let origin = telegram_delivery_origin(home_dir, task).map_err(CronDeliveryError::Refused)?;
                    if same_telegram_thread(task, &origin) {
                        if !duduclaw_core::gateway_instance::held(home_dir)
                            || delivery_failure_owner(home_dir, &task.id, &occurrence.generation)
                                .map_err(CronDeliveryError::Failed)?.is_none()
                        {
                            return Err(CronDeliveryError::Failed("scheduled delivery authority changed".into()));
                        }
                        let id = delivery_failures::claim_cron(home_dir, &task.id, &occurrence.generation, occurrence.slot.timestamp())
                            .map_err(CronDeliveryError::Failed)?;
                        Some(id.ok_or(CronDeliveryError::AlreadyClaimed)?)
                    } else {
                        // The existing send policy applies to the chat. A
                        // chat-level proof cannot authorize a thread receipt.
                        None
                    }
                } else {
                    None
                };
                let result = crate::telegram_send::send_cron_in_thread(&reqwest::Client::new(),
                    &crate::telegram::telegram_poll_api_base(&token), &effective_chat_id,
                    body.strip_prefix(&prefix).unwrap_or(&body), &task.name, &task.id, home_dir,
                    thread).await;
                if let Some(id) = claim {
                    let rejected = result.as_ref().is_err_and(|error| error.confirmed_rejection());
                    if let Err(error) = delivery_failures::complete_cron(home_dir, &id, rejected) {
                        warn!(%error, "scheduled delivery receipt could not be settled");
                    }
                }
                result.map_err(|e| CronDeliveryError::Failed(e.to_string()))?;
                Ok(body.clone())
            } else {
                send_cron_chunks(sender.as_ref(), channel, &body, &task.id,
                    crate::prompt_identity::read_default_language(home_dir).await.as_deref()).await
                    .map_err(|e| CronDeliveryError::Failed(format!("send_text failed: {e}")))
            }
        })).await
}

pub(crate) fn delivery_failure_generation(task: &CronTaskRow) -> Option<String> {
    use sha2::{Digest, Sha256};
    let chat = task.notify_chat_id.as_deref()?;
    let proof = task.notify_origin_proof.as_deref()?;
    let recipient = duduclaw_core::recipient_policy::channel_recipient("telegram", chat)?;
    if !task.enabled || task.trigger_kind != "time" || task.notify_channel.as_deref() != Some("telegram")
        || task.notify_origin.as_deref() != Some(recipient.as_str())
        || task.notify_thread_id.as_ref().is_some_and(|thread|
            !thread.parse::<i64>().is_ok_and(|id| id > 0 && id.to_string() == thread.as_str()))
    {
        return None;
    }
    let mut projection = serde_json::json!([
        task.id, task.created_at, task.updated_at, task.agent_id, task.cron, task.cron_timezone,
        task.on_behalf_of, recipient, proof,
    ]);
    // Preserve the established claim identity for non-threaded jobs.
    if let Some(thread) = &task.notify_thread_id {
        projection.as_array_mut()?.push(serde_json::json!(thread));
    }
    Some(format!("{:x}", Sha256::digest(projection.to_string())))
}

pub(crate) const DELIVERY_ORIGIN_UNREADABLE: &str = "cron_delivery_origin_unreadable";

pub(crate) fn delivery_failure_owner(home: &Path, id: &str, generation: &str) -> Result<Option<(String, String)>, String> {
    let Some(task) = CronStore::read_delivery_schedule(home, id)? else { return Ok(None); };
    if delivery_failure_generation(&task).as_deref() != Some(generation) { return Ok(None); }
    let origin = match telegram_delivery_origin(home, &task) {
        Ok(origin) => origin,
        Err(crate::recipient_guard::origin::OriginDenial::Unreadable) => {
            return Err(DELIVERY_ORIGIN_UNREADABLE.into());
        }
        Err(_) => return Ok(None),
    };
    Ok(same_telegram_thread(&task, &origin).then_some((origin.user_id, task.agent_id)))
}

fn telegram_delivery_origin(
    home: &Path, task: &CronTaskRow,
) -> Result<crate::recipient_guard::origin::OriginProof, crate::recipient_guard::origin::OriginDenial> {
    use crate::recipient_guard::origin::{OriginDenial, verify_read_only};
    let recipient = task.notify_origin.as_deref().ok_or(OriginDenial::NoProof)?;
    verify_read_only(home, &task.agent_id, recipient, task.notify_origin_proof.as_deref())
}

fn same_telegram_thread(task: &CronTaskRow, origin: &crate::recipient_guard::origin::OriginProof) -> bool {
    task.notify_thread_id.as_ref().is_none_or(|thread| {
        // Recipient policy intentionally normalizes a topic to its chat.
        // The persisted live turn still contains the exact topic coordinate.
        origin.channel == "telegram"
            && duduclaw_core::session_conversation(&origin.session) == format!("{}:{thread}", origin.recipient)
    })
}

/// Why a cron result was not delivered: a closed fire-time refusal of the
/// stored turn origin (recorded as `delivery_refused` + its code, never sent
/// elsewhere) or any other failure (`delivery_failed`).
#[derive(Debug)]
enum CronDeliveryError {
    AlreadyClaimed,
    Refused(crate::recipient_guard::origin::OriginDenial),
    Failed(String),
}

impl std::fmt::Display for CronDeliveryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AlreadyClaimed => f.write_str("scheduled notification already claimed"),
            Self::Refused(denial) => write!(f, "{denial}"),
            Self::Failed(message) => f.write_str(message),
        }
    }
}

impl From<String> for CronDeliveryError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

impl From<&str> for CronDeliveryError {
    fn from(message: &str) -> Self {
        Self::Failed(message.to_owned())
    }
}

impl From<crate::recipient_guard::ScheduledRefusal> for CronDeliveryError {
    fn from(refusal: crate::recipient_guard::ScheduledRefusal) -> Self {
        match refusal {
            crate::recipient_guard::ScheduledRefusal::Origin(denial) => Self::Refused(denial),
            crate::recipient_guard::ScheduledRefusal::Other(message) => Self::Failed(message),
        }
    }
}

async fn prepare_cron_message(
    home_dir: &Path,
    task: &CronTaskRow,
    response: &str,
    sender: &dyn crate::channel_sender::ChannelSender,
) -> String {
    // Process complete marker lines before clamping, including markers beyond
    // the text limit. Path validation remains in the ordinary reply pipeline.
    let delivered = crate::office_docs::process_deliverables(
        response, &home_dir.join("agents").join(&task.agent_id), home_dir, sender,
    ).await;
    format!("⏰ [{}] {}", task.name, delivered)
}

/// Channel limits are byte budgets here, conservatively below provider character limits.
async fn send_cron_chunks(sender: &dyn crate::channel_sender::ChannelSender, channel: &str,
    body: &str, id: &str, language: Option<&str>) -> Result<String, crate::channel_sender::ChannelSendError> {
    use crate::channel_format::limits;
    let limit = match channel {
        "discord" => limits::DISCORD_MESSAGE,
        "slack" => limits::SLACK_MESSAGE,
        "line" => limits::LINE_MESSAGE,
        "whatsapp" => limits::WHATSAPP_MESSAGE,
        // Leave room for provider renderers that add framing.
        "googlechat" => 3000,
        "teams" => 6000,
        "wecom" | "dingtalk" => 1500,
        _ => limits::TELEGRAM_MESSAGE,
    };
    let delivery = async {
        let mut accepted = String::new();
        let mut chars = body.chars().peekable();
        for index in 0..limits::DELIVERY_CHUNKS {
            let mut chunk = String::new();
            while let Some(&ch) = chars.peek() {
                if chunk.len() + ch.len_utf8() > limit { break; }
                chunk.push(ch);
                chars.next();
            }
            if index + 1 == limits::DELIVERY_CHUNKS && chars.peek().is_some() {
                chunk = crate::telegram_send::delivery_notice(language, false).into();
            }
            if !chunk.is_empty() {
                tokio::time::timeout(std::time::Duration::from_secs(45), sender.send_text_context(&chunk, "cron", id))
                    .await.map_err(|_| crate::channel_sender::ChannelSendError("Delivery request timeout".into()))??;
                accepted.push_str(&chunk);
            }
            if chars.peek().is_none() { break; }
        }
        Ok(accepted)
    };
    tokio::time::timeout(std::time::Duration::from_secs(120), delivery).await
        .map_err(|_| crate::channel_sender::ChannelSendError("Delivery budget exhausted".into()))?
}

/// [`deliver_cron_result`] for tests outside this module: an origin refusal
/// is its closed code, any other failure its message.
#[cfg(test)]
pub(crate) async fn deliver_cron_result_for_test(
    home_dir: &Path, task: &CronTaskRow, response: &str,
) -> Result<(), String> {
    deliver_cron_result(home_dir, task, response).await.map_err(|error| match error {
        CronDeliveryError::AlreadyClaimed => "already_claimed".into(),
        CronDeliveryError::Refused(denial) => denial.code().to_owned(),
        CronDeliveryError::Failed(message) => message,
    })
}

/// RM-124: append a cron result to the WebChat conversation that created
/// the schedule. Admitted by `recipient_guard::admit_scheduled_session`
/// (the row's gateway origin proof, then: session still live, same employee,
/// same dashboard account, account still allowed); a refusal drops the
/// message with an audit row. An origin refusal keeps its closed code.
async fn deliver_cron_result_webchat(
    home_dir: &Path,
    task: &CronTaskRow,
    session: &str,
    response: &str,
    question: Option<&crate::owner_ask::store::Ask>,
) -> Result<(), CronDeliveryError> {
    // A v1.81 row has no `notify_origin`; its WebChat target is the origin.
    let stored = crate::recipient_guard::StoredOrigin {
        recipient: crate::scheduled_webchat::stored_origin(task.notify_origin.as_deref(), session),
        proof: task.notify_origin_proof.as_deref(),
    };
    let result = match crate::recipient_guard::admit_scheduled_session(home_dir, &task.agent_id, stored, session).await {
        Err(refusal) => Err(CronDeliveryError::from(refusal)),
        Ok(()) if question.is_some() => {
            crate::scheduled_webchat::deliver_owner_question(home_dir, &task.agent_id, session,
                question.ok_or("question missing")?, response).await.map_err(CronDeliveryError::Failed)
        }
        Ok(()) => {
            let response = crate::office_docs::process_history_deliverables(
                response, &home_dir.join("agents").join(&task.agent_id), home_dir,
            ).await;
            Box::pin(crate::scheduled_webchat::deliver_scheduled(home_dir, &task.agent_id, session, &task.name, &response)).await
                .map_err(CronDeliveryError::Failed)
        }
    };
    if let Err(error) = &result {
        match error {
            CronDeliveryError::AlreadyClaimed => (),
            CronDeliveryError::Refused(denial) =>
                crate::recipient_guard::origin::audit_refusal(home_dir, &task.agent_id, "cron", &task.id, *denial),
            CronDeliveryError::Failed(reason) =>
                crate::scheduled_webchat::audit_drop(home_dir, &task.agent_id, "cron", &task.id, reason),
        }
        // RM-173 (e): a conversation that is gone (cleared by its user,
        // purged, recreated) can never receive this schedule again — pause
        // it instead of failing on every run. Other refusals (account
        // suspended, binding revoked) may be temporary and only drop.
        crate::scheduled_webchat::pause_if_target_gone(home_dir, &task.id, session).await;
    }
    result
}

/// Resolve a channel bot token for cron delivery with `reports_to` cascade.
///
/// Order of preference (v1.8.28):
///   1. The agent's own `agent.toml [channels.<ch>]`.
///   2. Walk up the `reports_to` chain until an ancestor with a token is
///      found (cycle-safe, bounded by `MAX_REPORTS_TO_HOPS`).
///   3. Global `config.toml [channels] <ch>_bot_token(_enc)` as last resort.
///
/// Step 2 is new in v1.8.28. It fixes the cron "Discord 401 Unauthorized"
/// loop that hit multi-bot setups: when a cron-fired agent (e.g. a
/// sub-agent under a TL) has no per-agent Discord token, the old cascade
/// fell straight to the global token. If the global token is a different
/// bot from the one that opened the notify thread, Discord returned 401
/// on every chunk. Walking `reports_to` lets the sub-agent inherit the
/// team root's bot token automatically.
async fn resolve_channel_token(home_dir: &Path, agent_id: &str, channel: &str) -> String {
    if let Some(tok) = crate::config_crypto::resolve_agent_channel_token_via_reports_to(
        home_dir, agent_id, channel,
    )
    .await
    {
        return tok.expose_owned();
    }

    // Global config fallback — only reached when nobody on the chain has
    // a per-agent token configured. Field names are NOT uniformly
    // `{channel}_bot_token` (LINE's is `line_channel_token`), so consult the
    // canonical mapping first and keep the pattern only as a last resort for
    // channels outside it.
    let field_base = crate::otp_delivery::token_field(channel)
        .map(str::to_string)
        .unwrap_or_else(|| format!("{channel}_bot_token"));
    crate::config_crypto::read_encrypted_config_field(home_dir, "channels", &field_base)
        .await
        .unwrap_or_default()
}

/// Best-effort typing indicator for a cron task's notify target.
/// Telegram-only for now (see `channel_typing::typing_guard_for`); returns
/// `None` for every other case (no notify target configured, non-Telegram
/// channel, empty resolved token) without affecting task execution.
async fn build_cron_typing_guard(
    home_dir: &Path,
    task: &CronTaskRow,
) -> Option<crate::channel_typing::TypingGuard> {
    if task.notify_channel.as_deref() != Some("telegram") {
        return None;
    }
    let chat_id = task.notify_chat_id.as_deref()?;
    let token = resolve_channel_token(home_dir, &task.agent_id, "telegram").await;
    crate::channel_typing::typing_guard_for(
        reqwest::Client::new(),
        "telegram",
        chat_id,
        task.notify_thread_id.as_deref(),
        &token,
    )
}

/// Build the `DUDUCLAW_REPLY_CHANNEL` string from a cron task's notify_*
/// fields, or `None` if the task has no notification target (so the
/// caller should skip the `REPLY_CHANNEL.scope`).
///
/// The grammar matches `mcp.rs::send_to_agent`'s callback parser:
///
///   `<channel_type>:<chat_id>[:<thread_id>]`
///
/// where trailing `thread_id` is only included when present. For Discord
/// threads stored as `notify_chat_id=<thread_id>, notify_thread_id=NULL`
/// (our v1.8.24 UPDATE shape), this emits `discord:<thread_id>` — the
/// MCP parser treats the id as the channel directly, matching Discord's
/// "thread IS a channel" API semantics. For `(chat_id=<channel_id>,
/// thread_id=<thread_id>)` both components are included.
///
/// Introduced in v1.8.25 so nested `send_to_agent` calls inside cron
/// agents register delegation callbacks and their replies get
/// forwarded + session-appended instead of silently dropped.
fn cron_reply_channel_string(task: &CronTaskRow) -> Option<String> {
    let channel = task.notify_channel.as_deref().filter(|s| !s.is_empty())?;
    // RM-124: a WebChat conversation is a history target, not a push target —
    // scoping it as REPLY_CHANNEL would make nested `send_to_agent` callbacks
    // and decision pushes try to *send* to it.
    if channel == crate::scheduled_webchat::CHANNEL {
        return None;
    }
    let chat = task.notify_chat_id.as_deref().filter(|s| !s.is_empty())?;
    match task.notify_thread_id.as_deref().filter(|s| !s.is_empty()) {
        Some(thread) => Some(format!("{channel}:{chat}:{thread}")),
        None => Some(format!("{channel}:{chat}")),
    }
}

/// Shared parsing for live cron loading and read-only cadence projections.
fn parse_task_schedule(task: &CronTaskRow) -> Result<(Schedule, Option<chrono_tz::Tz>), String> {
    let schedule = normalise_cron(&task.cron).parse::<Schedule>().map_err(|e| e.to_string())?;
    Ok((schedule, resolve_task_cron_tz(task)))
}

/// Next future cadence slot, not a guarantee that condition/admission gates pass.
/// Disabled jobs and invalid schedules have no next run. No state is changed.
pub(crate) fn next_run(task: &CronTaskRow, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    if !task.enabled { return None; }
    let (schedule, timezone) = parse_task_schedule(task).ok()?;
    let after = task.last_run_at.as_deref()
        .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
        .map(|at| now.max(at.with_timezone(&Utc))).unwrap_or(now);
    duduclaw_core::cron_tz::next_run_in_tz(&schedule, after, timezone)
}

/// Parse a task's `cron_timezone` column. Returns `None` for absent /
/// empty values (UTC / legacy behaviour) and for unknown IANA names —
/// the latter also emits a warn log once, at load time, so a typo is
/// visible in the scheduler output without spamming the per-tick loop.
fn resolve_task_cron_tz(task: &CronTaskRow) -> Option<chrono_tz::Tz> {
    let tz_name = task.cron_timezone.as_deref().unwrap_or("").trim();
    if tz_name.is_empty() {
        return None;
    }
    match duduclaw_core::parse_timezone(tz_name) {
        Some(tz) => Some(tz),
        None => {
            warn!(
                id = %task.id,
                name = %task.name,
                cron_timezone = tz_name,
                "Unknown cron_timezone on cron task — falling back to UTC. \
                 Use an IANA name like \"Asia/Taipei\"."
            );
            None
        }
    }
}

/// Normalise a cron expression to 6-field format (with seconds) and
/// translate numeric day-of-week from the Unix crontab convention
/// (`0`/`7` = Sunday, `1-5` = Mon–Fri) to the `cron` crate's Quartz
/// ordinals (`1` = Sunday). Delegates to the shared
/// [`duduclaw_core::cron_tz::normalise_cron`] so the scheduler, heartbeat,
/// and MCP validation all read expressions identically.
pub fn normalise_cron(expr: &str) -> String {
    duduclaw_core::cron_tz::normalise_cron(expr)
}

/// Start the cron scheduler as a background task. Returns the join handle
/// **and** a shared handle to the scheduler so other components
/// (dashboard handlers, MCP bridge) can call [`CronScheduler::reload_now`].
pub(crate) fn start_cron_scheduler(
    home_dir: PathBuf,
    store: Arc<CronStore>,
    registry: Arc<RwLock<AgentRegistry>>,
    reply_context: Arc<crate::channel_reply::ReplyContext>,
) -> (tokio::task::JoinHandle<()>, Arc<CronScheduler>) {
    let mut scheduler = CronScheduler::new(home_dir, store, registry);
    scheduler.reply_context = Some(reply_context);
    let scheduler = Arc::new(scheduler);
    let handle = {
        let sched = scheduler.clone();
        tokio::spawn(async move {
            sched.run().await;
        })
    };
    (handle, scheduler)
}

/// Standalone one-shot execution of a cron task by id **or** name, for
/// callers that do not hold a live [`CronScheduler`] handle — chiefly the
/// out-of-process MCP subprocess (`duduclaw mcp-server`), which shares the
/// same `<home>/cron_tasks.db` but has no in-memory scheduler.
///
/// Builds its own [`CronStore`] and a freshly-scanned [`AgentRegistry`] from
/// `home_dir`, then runs the **same** [`dispatch_cron_task`] path a
/// scheduled fire uses (trigger gate + execute + run recording). Unlike
/// [`CronScheduler::run_now`] this **blocks until the task completes** so the
/// MCP tool can report the outcome inline; the run is bounded by the shared
/// cross-process `dispatch_guard` breaker exactly like a scheduled fire.
///
/// Returns a short human-readable summary of the recorded run on success.
/// Refusal for a manual run of a workflow-bound routine without a caller
/// request id (MCP `run_cron_task`, `run_now`, any path that would invent one).
pub const WORKFLOW_MANUAL_REQUEST_ID_REQUIRED: &str = "這是已啟用工作流的排程，手動觸發只能由儀表板帶 request_id 進行（重試會接回同一個執行，不會重跑）";

pub async fn run_cron_task_now_standalone(
    home_dir: &Path,
    id_or_name: &str,
) -> Result<String, String> {
    run_cron_task_now_with(home_dir, id_or_name, true, &RealAgentInvoker).await
}

/// Retain the employee who initiated a manual run through the final transport
/// admission, even when the cron row belongs to a different employee.
#[derive(Debug)]
pub enum ManualCronError {
    Autonomy(Box<autonomy_gate::PauseInfo>),
    Other(String),
}

pub async fn run_cron_task_now_for_caller(
    home_dir: &Path,
    id: &str,
    caller: Option<&str>,
) -> Result<String, ManualCronError> {
    // MCP already authorized this exact row. A concurrent deletion must
    // never redirect the run to a row whose name happens to match the ID.
    let run = run_cron_task_now_with(home_dir, id, false, &RealAgentInvoker);
    let (result, pause) = crate::autonomous_runtime::capture_pause(async {
        match caller {
            Some(caller) => crate::autonomous_runtime::scope(home_dir, caller, &[], async {
                crate::autonomous_runtime::check_current().await?;
                run.await
            }).await,
            None => run.await,
        }
    }).await;
    match pause {
        Some(pause) => Err(ManualCronError::Autonomy(pause)),
        None => result.map_err(ManualCronError::Other),
    }
}

/// Injectable core of [`run_cron_task_now_standalone`] — parameterised over
/// the [`AgentInvoker`] so tests can substitute a mock for the real CLI.
async fn run_cron_task_now_with(
    home_dir: &Path,
    id_or_name: &str,
    allow_name: bool,
    invoker: &dyn AgentInvoker,
) -> Result<String, String> {
    let store = Arc::new(CronStore::open(home_dir)?);

    let row = match store.get(id_or_name).await? {
        Some(r) => r,
        None if allow_name => store.get_by_name(id_or_name).await?
            .ok_or_else(|| format!("找不到排程任務：{id_or_name}"))?,
        None => return Err("Cron task not found.".into()),
    };
    if store.workflow_binding(&row.id).await?.is_some() {
        return Err(WORKFLOW_MANUAL_REQUEST_ID_REQUIRED.into());
    }

    // Scan the agents directory so the invoker can resolve the target agent's
    // config exactly as the gateway would. Best-effort: a scan error still
    // lets the dispatch attempt proceed (and fail with a clear per-agent
    // error) rather than silently swallowing the run request.
    let mut registry = AgentRegistry::new(home_dir.join("agents"));
    if let Err(e) = registry.scan().await {
        warn!("run_cron_task_now_standalone: agent registry scan failed: {e}");
    }
    let registry = Arc::new(RwLock::new(registry));

    dispatch_cron_task(home_dir, &store, &registry, &row, invoker).await;

    // Re-read the row to report the recorded outcome (dispatch_cron_task may
    // have skipped execution at a fail-closed trigger gate, in which case the
    // run counters are unchanged — surface that honestly).
    let updated = store.get(&row.id).await?.unwrap_or(row);
    let status = updated.last_status.as_deref().unwrap_or("未執行");
    Ok(format!(
        "已觸發排程「{name}」（id: {id}）。狀態：{status}｜通知：{delivery}（{reason}）｜累計執行 {runs} 次（失敗 {fails} 次）",
        name = updated.name,
        id = updated.id,
        runs = updated.run_count,
        fails = updated.failure_count,
        delivery = updated.last_delivery_status.as_deref().unwrap_or("未傳送"),
        reason = updated.last_delivery_reason.as_deref().unwrap_or("-"),
    ))
}

#[cfg(test)]
#[path = "cron_routine_tests.rs"]
mod routine_tests;

#[cfg(test)]
#[path = "cron_principal_tests.rs"]
mod principal_tests;

#[cfg(test)]
mod tests {
    use super::*;
    mod owner_ask { include!("cron_owner_ask_tests.rs"); }

    #[test]
    fn routed_cron_tick_selects_the_same_slot_for_distinct_wakes() {
        let schedule = normalise_cron("*/15 * * * *").parse().unwrap();
        let datetime = |value| DateTime::parse_from_rfc3339(value).unwrap().with_timezone(&Utc);
        let created = "2026-01-01T00:00:01Z";
        let first = datetime("2026-01-01T00:30:04Z");
        let next = datetime("2026-01-01T00:30:28Z");
        let expected = datetime("2026-01-01T00:30:00Z");
        assert_eq!(routed_due_slot(&schedule, None, None, created, first), Some(expected));
        assert_eq!(routed_due_slot(&schedule, None, None, created, next), Some(expected));
        assert_eq!(routed_due_slot(&schedule, None, Some(first), created, next), None);
        assert_eq!(routed_due_slot(&schedule, None, None, "2026-01-01T00:30:02Z", next), None);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn real_cron_invoker_refuses_bad_employee_before_model_call() {
        let (home, ctx, _runtime, calls) = crate::channel_reply::entry_gate_test_helpers::owned_channel(
            duduclaw_core::types::RuntimeType::Codex).await;
        let path = {
            let reg = ctx.registry.read().await;
            crate::entry_gate::resolve_and_check(home.path(), &reg, "worker").unwrap().config_path
        };
        let mut doc: toml::Value = std::fs::read_to_string(&path).unwrap().parse().unwrap();
        doc["runtime"]["provider"] = toml::Value::String("claude".into());
        std::fs::write(path, toml::to_string(&doc).unwrap()).unwrap();
        let before = crate::model_call_probe::calls();
        let error = RealAgentInvoker.invoke(home.path(), &ctx.registry, "worker", "work").await.unwrap_err();
        assert_eq!(crate::entry_gate::background_refusal_code(&error), Some("model_provider_mismatch"));
        assert_eq!(crate::model_call_probe::calls(), before);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    }


    #[tokio::test]
    async fn cron_delivery_strips_markers_before_text_clamp() {
        let home = tempfile::tempdir().unwrap();
        let task = CronTaskRow::new("test".into(), "報告".into(), "worker".into(),
            "0 9 * * *".into(), "test".into());
        let raw = "/private/operator/report.pdf";
        for response in [format!("完成\n📎DELIVER:{raw}"),
            format!("{}\n📎DELIVER:{raw}", "文".repeat(3600))] {
            let body = prepare_cron_message(home.path(), &task, &response, &crate::channel_sender::NullSender).await;
            assert!(!body.contains("DELIVER:"));
            assert!(!body.contains("/private/operator"));
            assert!(body.starts_with("⏰ [報告]"));
        }
    }


    #[tokio::test]
    async fn legacy_null_cron_row_still_fires_utc_with_company_zone_set() {
        use chrono::TimeZone;
        let home = tempfile::tempdir().unwrap();
        let store = crate::cron_store::CronStore::open(home.path()).unwrap();
        let row = CronTaskRow::new("legacy".into(), "Legacy".into(), "worker".into(),
            "0 9 * * *".into(), "report".into());
        store.insert(&row).await.unwrap();
        std::fs::write(home.path().join("config.toml"), "[general]\ncompany_timezone = 'Asia/Taipei'\n").unwrap();
        assert_eq!(duduclaw_core::company_timezone::read(home.path()),
            duduclaw_core::company_timezone::CompanyZone::Set(chrono_tz::Asia::Taipei));
        let stored = store.get(&row.id).await.unwrap().unwrap();
        assert_eq!(stored.cron_timezone, None);
        let now = Utc.with_ymd_and_hms(2026, 11, 27, 0, 0, 0).unwrap();
        assert_eq!(next_run(&stored, now), Some(Utc.with_ymd_and_hms(2026, 11, 27, 9, 0, 0).unwrap()));
    }

    #[test]
    fn cron_next_run_matches_scheduler_in_taipei_and_new_york() {
        use chrono::TimeZone;
        let mut task = CronTaskRow::new("next".into(), "next".into(), "worker".into(),
            "0 9 * * 1-5".into(), "test".into());
        for (timezone, expected_hour) in [("Asia/Taipei", 1), ("America/New_York", 14)] {
            task.cron_timezone = Some(timezone.into());
            let now = Utc.with_ymd_and_hms(2026, 11, 2, 0, 0, 0).unwrap();
            let expected = Utc.with_ymd_and_hms(2026, 11, 2, expected_hour, 0, 0).unwrap();
            assert_eq!(next_run(&task, now), Some(expected));
            let (schedule, tz) = parse_task_schedule(&task).unwrap();
            assert!(!duduclaw_core::should_fire_in_tz(&schedule, Some(now), expected - chrono::Duration::seconds(1), tz));
            assert!(duduclaw_core::should_fire_in_tz(&schedule, Some(now), expected, tz));
            task.last_run_at = Some(expected.to_rfc3339());
            assert!(next_run(&task, now).unwrap() > expected);
            task.last_run_at = None;
        }
        task.enabled = false;
        assert!(next_run(&task, Utc::now()).is_none());
        assert!(crate::handlers::MethodHandler::cron_row_to_json(&task)["next_run"].is_null());
        task.enabled = true;
        task.cron = "invalid".into();
        assert!(next_run(&task, Utc::now()).is_none());
        assert!(crate::handlers::MethodHandler::cron_row_to_json(&task)["next_run"].is_null());
    }

    use std::sync::Mutex as StdMutex;

    /// Records every `(agent_id, prompt)` it is asked to invoke and returns a
    /// canned reply — a stand-in for the real Claude CLI call so the dispatch
    /// path can be exercised deterministically in a test.
    struct RecordingInvoker {
        calls: Arc<StdMutex<Vec<(String, String)>>>,
        reply: String,
        fail: bool,
    }

    #[async_trait::async_trait]
    impl AgentInvoker for RecordingInvoker {
        async fn invoke(
            &self,
            _home_dir: &Path,
            _registry: &Arc<RwLock<AgentRegistry>>,
            agent_id: &str,
            prompt: &str,
        ) -> Result<String, String> {
            self.calls
                .lock()
                .unwrap()
                .push((agent_id.to_string(), prompt.to_string()));
            if self.fail {
                Err("mock failure".to_string())
            } else {
                Ok(self.reply.clone())
            }
        }
    }

    fn active_agent(home: &Path, agent: &str) {
        let dir = home.join("agents").join(agent);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent.toml"), format!("[agent]\nname = {agent:?}\nstatus = \"active\"\n")).unwrap();
    }

    /// run-now goes through the SAME `dispatch_cron_task` path a scheduled
    /// fire uses: the mock invoker receives the canonical
    /// `[Scheduled Task: <name>] <task>` prompt and the run is recorded in
    /// the store (run_count bumped, last_status = success) — proving the
    /// manual trigger reuses the scheduled execution path end-to-end.
    #[tokio::test]
    async fn run_now_dispatch_uses_same_path_and_records_run() {
        let dir = tempfile::tempdir().unwrap();
        active_agent(dir.path(), "agnes");
        let store = Arc::new(CronStore::open(dir.path()).unwrap());
        let row = CronTaskRow::new(
            "rn1".into(),
            "Daily Digest".into(),
            "agnes".into(),
            "0 9 * * *".into(),
            "彙整今日郵件".into(),
        );
        store.insert(&row).await.unwrap();

        let calls = Arc::new(StdMutex::new(Vec::new()));
        let invoker = RecordingInvoker {
            calls: calls.clone(),
            reply: "done".into(),
            fail: false,
        };
        let registry = Arc::new(RwLock::new(AgentRegistry::new(dir.path().join("agents"))));

        dispatch_cron_task(dir.path(), &store, &registry, &row, &invoker).await;

        // The invoker saw exactly one call with the scheduled-fire prompt shape.
        let recorded = calls.lock().unwrap().clone();
        assert_eq!(recorded.len(), 1, "invoker should be called exactly once");
        assert_eq!(recorded[0].0, "agnes");
        assert_eq!(recorded[0].1, "[Scheduled Task: Daily Digest] 彙整今日郵件");

        // The run was recorded like any scheduled fire.
        let got = store.get("rn1").await.unwrap().unwrap();
        assert_eq!(got.run_count, 1);
        assert_eq!(got.failure_count, 0);
        assert_eq!(got.last_status.as_deref(), Some("success"));
    }

    #[tokio::test]
    async fn successful_execution_with_failed_delivery_records_both_outcomes() {
        let dir = tempfile::tempdir().unwrap();
        active_agent(dir.path(), "agnes");
        let store = Arc::new(CronStore::open(dir.path()).unwrap());
        let mut row = CronTaskRow::new("delivery-failure".into(), "Daily".into(), "agnes".into(), "0 9 * * *".into(), "report".into());
        row.notify_channel = Some("googlechat".into());
        row.notify_chat_id = Some("spaces/NOT_CONFIGURED".into());
        store.insert(&row).await.unwrap();
        let invoker = RecordingInvoker { calls: Arc::new(StdMutex::new(Vec::new())), reply: "done".into(), fail: false };
        let registry = Arc::new(RwLock::new(AgentRegistry::new(dir.path().join("agents"))));
        dispatch_cron_task(dir.path(), &store, &registry, &row, &invoker).await;
        let got = store.get(&row.id).await.unwrap().unwrap();
        assert_eq!(got.last_status.as_deref(), Some("success"));
        assert_eq!(got.last_delivery_status.as_deref(), Some("delivery_failed"));
        assert_eq!(got.last_delivery_reason.as_deref(), Some("notification_delivery_failed"));
        assert_eq!(store.list_all().await.unwrap()[0].last_delivery_status, got.last_delivery_status);
    }

    /// A failing invoke is recorded as a failed run through the same path.
    #[tokio::test]
    async fn run_now_dispatch_records_failure() {
        let dir = tempfile::tempdir().unwrap();
        active_agent(dir.path(), "agnes");
        let store = Arc::new(CronStore::open(dir.path()).unwrap());
        let row = CronTaskRow::new(
            "rn2".into(),
            "Boom".into(),
            "agnes".into(),
            "0 9 * * *".into(),
            "do stuff".into(),
        );
        store.insert(&row).await.unwrap();

        let calls = Arc::new(StdMutex::new(Vec::new()));
        let invoker = RecordingInvoker {
            calls: calls.clone(),
            reply: String::new(),
            fail: true,
        };
        let registry = Arc::new(RwLock::new(AgentRegistry::new(dir.path().join("agents"))));

        dispatch_cron_task(dir.path(), &store, &registry, &row, &invoker).await;

        assert_eq!(calls.lock().unwrap().len(), 1);
        let got = store.get("rn2").await.unwrap().unwrap();
        assert_eq!(got.run_count, 1);
        assert_eq!(got.failure_count, 1);
        assert_eq!(got.last_status.as_deref(), Some("failure"));
    }

    /// The standalone (MCP-facing) entry point resolves by name, runs the same
    /// dispatch path (mock invoker), and reports the recorded outcome. Uses
    /// the injectable core so the real CLI is never spawned in a test.
    #[tokio::test]
    async fn standalone_run_now_resolves_and_reports() {
        let dir = tempfile::tempdir().unwrap();
        active_agent(dir.path(), "agnes");
        let store = CronStore::open(dir.path()).unwrap();
        let row = CronTaskRow::new(
            "sr1".into(),
            "Weekly".into(),
            "agnes".into(),
            "0 17 * * 5".into(),
            "週報".into(),
        );
        store.insert(&row).await.unwrap();
        drop(store);

        let calls = Arc::new(StdMutex::new(Vec::new()));
        let invoker = RecordingInvoker {
            calls: calls.clone(),
            reply: "ok".into(),
            fail: false,
        };

        // Unknown id → clear error, no dispatch.
        let err = run_cron_task_now_with(dir.path(), "nope", true, &invoker)
            .await
            .unwrap_err();
        assert!(err.contains("找不到"), "unexpected error: {err}");
        assert!(calls.lock().unwrap().is_empty());

        // A missing exact ID cannot be reinterpreted as somebody else's name.
        assert!(run_cron_task_now_with(dir.path(), "Weekly", false, &invoker).await.is_err());
        assert!(calls.lock().unwrap().is_empty());

        // Resolve by name → runs the dispatch path and reports a success summary.
        let summary = run_cron_task_now_with(dir.path(), "Weekly", true, &invoker)
            .await
            .unwrap();
        assert!(summary.contains("Weekly"), "summary: {summary}");
        assert!(summary.contains("success"), "summary: {summary}");
        let exact = run_cron_task_now_with(dir.path(), "sr1", false, &invoker).await.unwrap();
        assert!(exact.contains("sr1") && exact.contains("success"), "summary: {exact}");
        assert_eq!(calls.lock().unwrap().len(), 2);
        let store = CronStore::open(dir.path()).unwrap();
        let got = store.get("sr1").await.unwrap().unwrap();
        assert_eq!(
            got.run_count, 2,
            "each successful manual call should record one run"
        );
    }

    fn task_with_notify(
        channel: Option<&str>,
        chat: Option<&str>,
        thread: Option<&str>,
    ) -> CronTaskRow {
        let mut row = CronTaskRow::new(
            "test-id".to_string(),
            "test-name".to_string(),
            "agnes".to_string(),
            "0 * * * *".to_string(),
            "do stuff".to_string(),
        );
        row.notify_channel = channel.map(str::to_string);
        row.notify_chat_id = chat.map(str::to_string);
        row.notify_thread_id = thread.map(str::to_string);
        row
    }

    #[tokio::test]
    async fn deliver_telegram_records_only_accepted_chunks_once() {
        use crate::conversation_ledger::delivery::tests::{seed, notices};
        for mode in ["success", "failure", "partial", "disabled", "refused", "capped"] {
            let provider = crate::test_channel_provider::TestChannelProvider::start().await;
            let home = tempfile::tempdir().unwrap();
            active_agent(home.path(), "agnes");
            std::fs::write(home.path().join("config.toml"), format!(
                "[channels]\ntelegram_bot_token = {:?}\nrecord_outbound_notices = {}\n[security]\nrecipient_guard = 'off'\n",
                provider.token, mode != "disabled")).unwrap();
            seed(home.path(), "agnes", "telegram:42:7").await;
            let mut task = task_with_notify(Some("telegram"), Some("42"), Some("7"));
            task.name = "每天摘要".into();
            if mode == "refused" {
                task.notify_origin = Some("telegram:42".into());
                task.notify_origin_proof = Some("invalid-proof".into());
            }
            if mode == "partial" {
                provider.enqueue_response("sendMessage", serde_json::json!({"ok":true,"result":{}}));
            }
            if matches!(mode, "failure" | "partial") {
                provider.enqueue_response("sendMessage", serde_json::json!({"__status":403,"ok":false,"description":"Forbidden"}));
            }
            let text = format!("{}未送出的尾端", "貓🙂".repeat(if mode == "capped" { 15000 } else { 1200 }));
            let error = deliver_cron_result(home.path(), &task, &text).await.unwrap_err();
            assert_eq!(error.to_string(), crate::session::routed_takeover::BACKGROUND_REVIEW, "{mode}");
            assert!(provider.requests().is_empty(), "{mode}");
            assert!(notices(home.path()).is_empty(), "{mode}");
            let conn = rusqlite::Connection::open(home.path().join("sessions.db")).unwrap();
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM routed_background_review_v1 WHERE kind='cron.deliver' AND source_ref=?1",
                [&task.id], |row| row.get(0),
            ).unwrap();
            assert_eq!(count, 1, "{mode}");
            drop(conn);
            if mode == "refused" {
                continue;
            }

            // The routed entry point cannot reach Telegram without verified
            // authority. Check accepted chunks directly at the sender boundary.
            let (sent, accepted) = crate::telegram_send::track_delivered(
                crate::telegram_send::send_cron_in_thread(
                    &reqwest::Client::new(), &crate::telegram::telegram_poll_api_base(&provider.token),
                    "42", &text, &task.name, &task.id, home.path(), Some(7),
                ),
            ).await;
            assert_eq!(sent.is_ok(), matches!(mode, "success" | "disabled" | "capped"), "{mode}");
            let requests = provider.requests();
            assert!(!requests.is_empty(), "{mode}");
            assert!(requests.iter().all(|r| r.body["message_thread_id"] == 7), "{mode}");
            let accepted_requests = match mode { "failure" => 0, "partial" => 1, _ => requests.len() };
            let sent_body: String = requests.iter().take(accepted_requests)
                .map(|r| r.body["text"].as_str().unwrap()).collect();
            assert_eq!(accepted, sent_body, "{mode}");
            if matches!(mode, "partial" | "capped") {
                assert!(!accepted.contains("未送出的尾端"), "{mode}");
            }
            seed(home.path(), "agnes", "discord:42").await;
            let landing = crate::conversation_ledger::resolve_landing(
                home.path(), "discord", "42", None, None, "agnes", None,
            ).await.ok();
            assert_eq!(landing.is_none(), mode == "disabled", "{mode}");
            if !accepted.is_empty() {
                crate::conversation_ledger::delivery::record_delivery(
                    home.path(), landing.as_ref(), "discord",
                    crate::session_notice::NoticeKind::ScheduledResult, "cron", &task.name,
                    async { Ok::<_, String>(accepted.clone()) },
                ).await.unwrap();
            }
            let rows = notices(home.path());
            if matches!(mode, "failure" | "disabled") {
                assert!(rows.is_empty(), "{mode}");
            } else {
                assert_eq!(rows.len(), 1, "{mode}");
                assert_eq!(rows[0].0, "discord:42");
                assert_eq!(rows[0].1, "scheduled_result");
                assert_eq!(crate::session_notice::notice_name(&rows[0].2).as_deref(), Some("每天摘要"));
                assert_eq!(crate::session_notice::strip_envelope(&rows[0].2), accepted);
            }
        }
    }

    #[test]
    fn reply_channel_none_when_notify_unset() {
        assert_eq!(
            cron_reply_channel_string(&task_with_notify(None, None, None)),
            None
        );
        // Partial — channel but no chat — also None (deliver_cron_result
        // would reject this anyway).
        assert_eq!(
            cron_reply_channel_string(&task_with_notify(Some("discord"), None, None)),
            None
        );
        // Empty strings treated same as missing.
        assert_eq!(
            cron_reply_channel_string(&task_with_notify(Some(""), Some(""), None)),
            None
        );
    }

    #[test]
    fn reply_channel_discord_thread_as_chat_id() {
        // Our v1.8.24 UPDATE shape: thread_id baked into chat_id, separate
        // thread_id column left NULL. Discord's API treats the thread id
        // as a channel id for POST purposes, so this matches what
        // deliver_cron_result already does.
        let task = task_with_notify(Some("discord"), Some("1495935398852038686"), None);
        assert_eq!(
            cron_reply_channel_string(&task).as_deref(),
            Some("discord:1495935398852038686"),
        );
    }

    #[test]
    fn reply_channel_with_separate_thread_id() {
        // Alternative shape: chat_id is parent channel, thread_id is
        // separate. Emits the 3-field form mcp.rs knows how to parse.
        let task = task_with_notify(Some("discord"), Some("parent-channel"), Some("thread-42"));
        assert_eq!(
            cron_reply_channel_string(&task).as_deref(),
            Some("discord:parent-channel:thread-42"),
        );
    }

    #[test]
    fn reply_channel_telegram_without_thread() {
        let task = task_with_notify(Some("telegram"), Some("12345"), None);
        assert_eq!(
            cron_reply_channel_string(&task).as_deref(),
            Some("telegram:12345"),
        );
    }

    #[test]
    fn reply_channel_telegram_with_topic_thread() {
        // Telegram forum topics use a numeric thread_id.
        let task = task_with_notify(Some("telegram"), Some("12345"), Some("6789"));
        assert_eq!(
            cron_reply_channel_string(&task).as_deref(),
            Some("telegram:12345:6789"),
        );
    }

    // ── W3-1 (D5): a routine's result must not land in a conversation a
    //    human has taken over. ──

    fn begin_takeover(home: &Path, channel: &str, chat_id: &str) {
        duduclaw_core::takeover_state::begin(
            home,
            &duduclaw_core::takeover_state::BeginRequest {
                conversation: format!("{channel}:{chat_id}"),
                agent_id: "agnes".into(),
                holder_user_id: "555".into(),
                holder_display: "王小明".into(),
            },
            &duduclaw_core::takeover_state::TakeoverConfig::default(),
            chrono::Utc::now(),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn cron_delivery_is_skipped_while_a_human_holds_the_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let _sessions = crate::session::SessionManager::new(&home.join("sessions.db")).unwrap();
        let provider = crate::test_channel_provider::TestChannelProvider::start().await;
        std::fs::write(home.join("config.toml"), format!("[channels]\ntelegram_bot_token={:?}\n", provider.token)).unwrap();
        let task = task_with_notify(Some("telegram"), Some("12345"), None);
        let deliver = || deliver_cron_result(home, &task, "結果");
        assert_eq!(deliver().await.unwrap_err().to_string(), crate::session::routed_takeover::BACKGROUND_REVIEW);
        begin_takeover(home, "telegram", "12345");
        assert_eq!(deliver().await.unwrap_err().to_string(), crate::session::routed_takeover::BACKGROUND_REVIEW);
        assert!(provider.requests().is_empty());
        assert!(crate::conversation_ledger::delivery::tests::notices(home).is_empty());
        let conn = rusqlite::Connection::open(home.join("sessions.db")).unwrap();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM routed_background_review_v1 WHERE kind='cron.deliver' AND source_ref=?1",
            [&task.id], |row| row.get(0),
        ).unwrap();
        assert_eq!(count, 1);
    }

    #[tokio::test]
    async fn cron_delivery_to_another_conversation_is_unaffected() {
        let dir = tempfile::tempdir().unwrap();
        begin_takeover(dir.path(), "telegram", "12345");
        let other = task_with_notify(Some("telegram"), Some("99999"), None);
        assert!(
            deliver_cron_result(dir.path(), &other, "結果")
                .await
                .is_err(),
            "a takeover must not mute unrelated conversations"
        );
    }

    #[tokio::test]
    async fn cron_discord_thread_delivery_respects_a_thread_takeover() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let _sessions = crate::session::SessionManager::new(&home.join("sessions.db")).unwrap();
        let provider = crate::test_channel_provider::TestChannelProvider::start().await;
        std::fs::write(home.join("config.toml"), format!("[channels]\ndiscord_bot_token={:?}\n", provider.token)).unwrap();
        begin_takeover(home, "discord", "thread-42");
        let mut task = task_with_notify(Some("discord"), Some("parent"), Some("thread-42"));
        assert_eq!(deliver_cron_result(home, &task, "結果").await.unwrap_err().to_string(),
            crate::session::routed_takeover::BACKGROUND_REVIEW);
        task.notify_chat_id = Some("thread-42".into());
        task.notify_thread_id = None;
        assert_eq!(deliver_cron_result(home, &task, "結果").await.unwrap_err().to_string(),
            crate::session::routed_takeover::BACKGROUND_REVIEW);
        let conn = rusqlite::Connection::open(home.join("sessions.db")).unwrap();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM routed_background_review_v1 WHERE kind='cron.deliver' AND source_ref=?1",
            [&task.id], |row| row.get(0),
        ).unwrap();
        assert_eq!(count, 1, "both spellings address the same held thread");
        assert!(provider.requests().is_empty());
        assert!(crate::conversation_ledger::delivery::tests::notices(home).is_empty());
    }

    // ── RM-124: schedules created from WebChat report back into it. ──

    /// A schedule created from the fixture's WebChat conversation: the target
    /// is the stored origin and carries the gateway proof id minted for it.
    fn webchat_task(agent: &str, f: &crate::scheduled_webchat::tests::Fixture) -> CronTaskRow {
        let mut row = task_with_notify(Some("webchat"), Some(&f.target), None);
        row.agent_id = agent.to_string();
        row.name = "每日摘要".to_string();
        row.notify_origin = Some(f.target.clone());
        row.notify_origin_proof = Some(f.proof.clone());
        row
    }

    #[tokio::test]
    async fn cron_webchat_delivery_appends_to_the_origin_conversation() {
        let f = crate::scheduled_webchat::tests::fixture("agnes").await;
        let task = webchat_task("agnes", &f);
        deliver_cron_result(f.home.path(), &task, "今天沒有待辦").await.unwrap();
        let stored = crate::scheduled_webchat::tests::messages(&f).await;
        assert_eq!(stored.len(), 1);
        let notice = &stored[0];
        assert!(notice.starts_with("<channel_notice kind=\"scheduled_result\" source=\"cron\" name=\"每日摘要\" from=\"agnes\" sent_at=\""));
        assert!(notice.contains("sent_at=\""));
        assert_eq!(crate::session_notice::display_envelope(notice), "每日摘要\n\n今天沒有待辦");
        // Bounded like the other channel deliveries.
        let long = "x".repeat(crate::scheduled_webchat::MAX_RESULT_CHARS * 2);
        deliver_cron_result(f.home.path(), &task, &long).await.unwrap();
        let last = crate::scheduled_webchat::tests::messages(&f).await.pop().unwrap();
        assert!(last.ends_with("\n</channel_notice>"));
        let payload = crate::session_notice::strip_envelope(&last);
        assert!(payload.ends_with("[…truncated]"));
        assert!(payload.chars().count() < crate::scheduled_webchat::MAX_RESULT_CHARS + 64);
        // Never a REPLY_CHANNEL push target.
        assert_eq!(cron_reply_channel_string(&task), None);
    }

    #[tokio::test]
    async fn cron_webchat_delivery_is_dropped_when_ownership_is_lost() {
        let f = crate::scheduled_webchat::tests::fixture("agnes").await;
        let h = f.home.path();
        let db = duduclaw_auth::UserDb::new(&h.join("users.db")).unwrap();
        db.unbind_agent(&f.user, "agnes").unwrap();
        assert!(deliver_cron_result(h, &webchat_task("agnes", &f), "secret").await.is_err());
        db.bind_agent(&f.user, "agnes", duduclaw_auth::AccessLevel::Operator).unwrap();
        db.set_user_status(&f.user, duduclaw_auth::UserStatus::Suspended).unwrap();
        assert!(deliver_cron_result(h, &webchat_task("agnes", &f), "secret").await.is_err());
        db.set_user_status(&f.user, duduclaw_auth::UserStatus::Active).unwrap();
        // A row re-pointed at another employee's schedule is dropped too.
        assert!(deliver_cron_result(h, &webchat_task("bob", &f), "secret").await.is_err());
        // Permanently deleted conversation; delete_session only archives.
        let manager = crate::session::SessionManager::new(&h.join("sessions.db")).unwrap();
        manager.purge_session(&f.session).await.unwrap();
        assert!(deliver_cron_result(h, &webchat_task("agnes", &f), "secret").await.is_err());
        assert!(crate::scheduled_webchat::tests::messages(&f).await.is_empty());
        // The gateway record is re-checked first, so each refusal is a closed origin code.
        let audit = std::fs::read_to_string(h.join("tool_calls.jsonl")).unwrap();
        for code in ["origin_access_revoked", "origin_account_inactive", "origin_proof_invalid", "origin_conversation_changed"] {
            assert!(audit.contains(code), "{code}");
        }
    }

    /// A WebChat schedule without a gateway proof (legacy row) is refused
    /// `origin_unproven` and nothing lands in the conversation.
    #[tokio::test]
    async fn cron_webchat_delivery_without_a_proof_is_refused() {
        let f = crate::scheduled_webchat::tests::fixture("agnes").await;
        let mut legacy = webchat_task("agnes", &f);
        legacy.notify_origin = None;
        legacy.notify_origin_proof = None;
        match deliver_cron_result(f.home.path(), &legacy, "secret").await {
            Err(CronDeliveryError::Refused(denial)) => assert_eq!(denial.code(), "origin_unproven"),
            other => panic!("expected an origin refusal, got {other:?}"),
        }
        assert!(crate::scheduled_webchat::tests::messages(&f).await.is_empty());
    }

    #[tokio::test]
    async fn cron_webchat_delivery_restores_an_archived_conversation() {
        let f = crate::scheduled_webchat::tests::fixture("agnes").await;
        let manager = crate::session::SessionManager::new(&f.home.path().join("sessions.db")).unwrap();
        // RM-173: archived by the inactivity task (a user clear moves the
        // conversation away instead — see the next test).
        manager.acquire().await.execute(
            "UPDATE sessions SET archived_at=?2, archive_reason='retention' WHERE id=?1",
            rusqlite::params![f.session, chrono::Utc::now().to_rfc3339()],
        ).unwrap();
        deliver_cron_result(f.home.path(), &webchat_task("agnes", &f), "今天沒有待辦")
            .await.unwrap();
        let stored = crate::scheduled_webchat::tests::messages(&f).await;
        assert_eq!(stored.len(), 1);
        let notice = &stored[0];
        assert!(notice.starts_with("<channel_notice kind=\"scheduled_result\" source=\"cron\" name=\"每日摘要\" from=\"agnes\" sent_at=\""));
        assert_eq!(crate::session_notice::display_envelope(notice), "每日摘要\n\n今天沒有待辦");
        let conn = manager.acquire().await;
        let archived_at: Option<String> = conn.query_row(
            "SELECT archived_at FROM sessions WHERE id=?1",
            rusqlite::params![f.session], |row| row.get(0),
        ).unwrap();
        assert_eq!(archived_at, None);
    }

    #[tokio::test]
    async fn cron_webchat_delivery_never_lands_in_a_user_cleared_conversation() {
        let f = crate::scheduled_webchat::tests::fixture("agnes").await;
        let manager = crate::session::SessionManager::new(&f.home.path().join("sessions.db")).unwrap();
        manager.delete_session(&f.session).await.unwrap();
        // The target id no longer has a row (moved to `#cleared:`): refused.
        assert!(
            deliver_cron_result(f.home.path(), &webchat_task("agnes", &f), "今天沒有待辦")
                .await
                .is_err()
        );
        assert!(manager.session_agent(&f.session).await.unwrap().is_none());
    }

    /// RM-173 (e): a schedule whose conversation is gone is paused on the
    /// refused run instead of failing forever; a refusal that may be
    /// temporary (binding revoked) only drops.
    #[tokio::test]
    async fn cron_webchat_delivery_pauses_the_schedule_when_its_conversation_is_gone() {
        let f = crate::scheduled_webchat::tests::fixture("agnes").await;
        let h = f.home.path();
        let store = CronStore::open(h).unwrap();
        let task = webchat_task("agnes", &f);
        store.insert(&task).await.unwrap();
        // Temporary refusal: dropped, schedule stays enabled.
        let db = duduclaw_auth::UserDb::new(&h.join("users.db")).unwrap();
        db.unbind_agent(&f.user, "agnes").unwrap();
        assert!(deliver_cron_result(h, &task, "x").await.is_err());
        assert!(store.get(&task.id).await.unwrap().unwrap().enabled);
        db.bind_agent(&f.user, "agnes", duduclaw_auth::AccessLevel::Operator).unwrap();
        // The conversation was replaced (different row at the same id): paused.
        let manager = crate::session::SessionManager::new(&h.join("sessions.db")).unwrap();
        manager
            .acquire()
            .await
            .execute(
                "UPDATE sessions SET created_at='2000-01-01T00:00:00Z' WHERE id=?1",
                rusqlite::params![f.session],
            )
            .unwrap();
        assert!(deliver_cron_result(h, &task, "x").await.is_err());
        let row = store.get(&task.id).await.unwrap().unwrap();
        assert!(!row.enabled, "paused");
        assert_eq!(row.last_status.as_deref(), Some("skipped"));
        assert!(crate::scheduled_webchat::tests::messages(&f).await.is_empty());
    }
    #[tokio::test]
    async fn autonomy_pause_cron_records_skip_then_resume_invokes() {
        let dir = tempfile::tempdir().unwrap();
        active_agent(dir.path(), "agnes");
        let store = Arc::new(CronStore::open(dir.path()).unwrap());
        let row = CronTaskRow::new("pause-cron".into(), "Paused job".into(), "agnes".into(), "0 9 * * *".into(), "work".into());
        store.insert(&row).await.unwrap();
        let calls = Arc::new(StdMutex::new(Vec::new()));
        let invoker = RecordingInvoker { calls: calls.clone(), reply: "done".into(), fail: false };
        let registry = Arc::new(RwLock::new(AgentRegistry::new(dir.path().join("agents"))));
        for target in [Some("agnes"), None] {
            autonomy_gate::set_pause(dir.path(), target, "operator request", "user").unwrap();
            dispatch_cron_task(dir.path(), &store, &registry, &row, &invoker).await;
            assert!(calls.lock().unwrap().is_empty());
            let skipped = store.get(&row.id).await.unwrap().unwrap();
            assert_eq!(skipped.last_status.as_deref(), Some("skipped"));
            assert_eq!((skipped.run_count, skipped.failure_count), (0, 0));
            assert!(skipped.last_error.unwrap().contains("autonomy paused"));
            autonomy_gate::resume(dir.path(), target).unwrap();
        }
        dispatch_cron_task(dir.path(), &store, &registry, &row, &invoker).await;
        assert_eq!(calls.lock().unwrap().len(), 1);
        assert_eq!(store.get(&row.id).await.unwrap().unwrap().last_status.as_deref(), Some("success"));
    }

    #[tokio::test]
    async fn autonomy_pause_cron_default_alias_uses_the_main_employee() {
        let (dir, reg) = crate::trigger_route::tests::registry(false).await;
        let agent = reg.main_agent().unwrap().config.agent.name.clone();
        let registry = Arc::new(RwLock::new(reg));
        let store = Arc::new(CronStore::open(dir.path()).unwrap());
        let row = CronTaskRow::new("alias-cron".into(), "Legacy".into(), "default".into(), "0 9 * * *".into(), "work".into());
        store.insert(&row).await.unwrap();
        let calls = Arc::new(StdMutex::new(Vec::new()));
        let invoker = RecordingInvoker { calls: calls.clone(), reply: "done".into(), fail: false };
        autonomy_gate::set_pause(dir.path(), Some(&agent), "pause", "user").unwrap();
        dispatch_cron_task(dir.path(), &store, &registry, &row, &invoker).await;
        assert!(calls.lock().unwrap().is_empty());
        autonomy_gate::resume(dir.path(), Some(&agent)).unwrap();
        dispatch_cron_task(dir.path(), &store, &registry, &row, &invoker).await;
        assert_eq!(calls.lock().unwrap()[0].0, agent);
        assert_eq!(store.get(&row.id).await.unwrap().unwrap().last_status.as_deref(), Some("success"));
    }


    #[tokio::test]
    async fn manual_cron_reports_caller_pause_as_typed_refusal() {
        let home = tempfile::tempdir().unwrap();
        active_agent(home.path(), "alice");
        active_agent(home.path(), "bob");
        let store = CronStore::open(home.path()).unwrap();
        let row = CronTaskRow::new(
            "manual-pause".into(), "Manual job".into(), "bob".into(),
            "0 9 * * *".into(), "work".into(),
        );
        store.insert(&row).await.unwrap();
        autonomy_gate::set_pause(home.path(), Some("alice"), "pause caller", "operator").unwrap();
        let result = run_cron_task_now_for_caller(home.path(), &row.id, Some("alice")).await;
        match result {
            Err(ManualCronError::Autonomy(pause)) => assert_eq!(pause.reason, "agent_pause"),
            other => panic!("expected typed autonomy refusal, got {other:?}"),
        }
        assert_eq!(store.get(&row.id).await.unwrap().unwrap().run_count, 0);
    }

    /// H2: an origin refusal stays a typed refusal end to end, so the run
    /// records `delivery_refused` with the closed code (not a send failure).
    #[test]
    fn origin_refusal_maps_to_a_closed_delivery_reason() {
        use crate::recipient_guard::{ScheduledRefusal, origin::OriginDenial};
        let refused = CronDeliveryError::from(ScheduledRefusal::Origin(OriginDenial::IdentityUnbound));
        assert!(matches!(refused, CronDeliveryError::Refused(OriginDenial::IdentityUnbound)));
        assert!(refused.to_string().starts_with("origin_identity_unbound"));
        let failed = CronDeliveryError::from(ScheduledRefusal::Other("policy unreadable".into()));
        assert!(matches!(failed, CronDeliveryError::Failed(_)));
    }

    #[test]
    fn scoped_schedule_skip_notice_is_fixed_and_row_independent() {
        // No row or member-controlled text can be passed to the notice builder.
        let notice: fn() -> &'static str = scoped_schedule_skip_notice;
        assert_eq!(notice(), "有一筆成員排程已被略過：它的時區有夏令時間，或間隔少於 15 分鐘。請到「自動化」頁查看標示「已略過」的排程。");
    }

    /// v1.79.3 stored the host zone with `on_behalf_of` for member schedules.
    /// A fixed-offset zone runs again; a DST zone is skipped with a visible
    /// reason that is written once, not on every reload.
    #[tokio::test]
    async fn scoped_schedule_legacy_fixed_zone_runs_and_dst_refusal_is_recorded_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(CronStore::open(dir.path()).unwrap());
        let mut legacy = CronTaskRow::new("legacy-taipei".into(), "Morning".into(), "agnes".into(),
            "0 9 * * *".into(), "report".into());
        legacy.on_behalf_of = Some("user:member".into());
        legacy.cron_timezone = Some("Asia/Taipei".into());
        assert!(scoped_schedule_allowed(&legacy));
        store.insert(&legacy).await.unwrap();
        let mut dst = legacy.clone();
        dst.id = "legacy-new-york".into();
        dst.cron_timezone = None;
        store.insert(&dst).await.unwrap();
        // Simulate an older writer: the store now refuses this zone itself.
        rusqlite::Connection::open(dir.path().join("cron_tasks.db")).unwrap()
            .execute("UPDATE cron_tasks SET cron_timezone='America/New_York' WHERE id='legacy-new-york'", [])
            .unwrap();
        let stale = store.get("legacy-new-york").await.unwrap().unwrap();
        assert!(!scoped_schedule_allowed(&stale));

        let registry = Arc::new(RwLock::new(AgentRegistry::new(dir.path().join("agents"))));
        let scheduler = CronScheduler::new(dir.path().to_path_buf(), store.clone(), registry);
        scheduler.reload().await;
        let live: Vec<String> = scheduler.tasks.read().await.iter().map(|t| t.task.id.clone()).collect();
        assert_eq!(live, vec!["legacy-taipei".to_string()]);
        assert!(store.get("legacy-taipei").await.unwrap().unwrap().last_status.is_none());
        let recorded = store.get("legacy-new-york").await.unwrap().unwrap();
        assert_eq!(recorded.last_status.as_deref(), Some("skipped"));
        assert_eq!(recorded.last_error.as_deref(), Some(SCOPED_SCHEDULE_SKIPPED));
        assert!(recorded.last_run_at.is_none(), "nothing ran");
        assert!(recorded.enabled);

        // Neither a fresh reload nor a caller holding the stale row rewrites it.
        scheduler.reload().await;
        assert!(!scoped_schedule_admitted(dir.path(), &store, &stale).await);
        assert!(!store.record_scoped_schedule_skip(&stale.id, SCOPED_SCHEDULE_SKIPPED).await.unwrap());
        let again = store.get("legacy-new-york").await.unwrap().unwrap();
        assert_eq!(again.updated_at, recorded.updated_at, "reason written once");

        // An external/admin repair is picked up by the next admission, before a run.
        let conn = rusqlite::Connection::open(dir.path().join("cron_tasks.db")).unwrap();
        conn.execute("UPDATE cron_tasks SET cron_timezone='Asia/Taipei',last_run_at='2026-06-01T00:00:00Z',run_count=4,failure_count=2 WHERE id='legacy-new-york'", []).unwrap();
        conn.execute_batch("CREATE TABLE status_writes (count INTEGER NOT NULL);
            INSERT INTO status_writes VALUES (0);
            CREATE TRIGGER count_status_writes AFTER UPDATE OF last_status,last_error ON cron_tasks
            BEGIN UPDATE status_writes SET count=count+1; END;").unwrap();
        let repaired = store.get(&stale.id).await.unwrap().unwrap();
        assert!(scoped_schedule_admitted(dir.path(), &store, &repaired).await);
        let cleared = store.get(&stale.id).await.unwrap().unwrap();
        assert!(cleared.last_status.is_none());
        assert!(cleared.last_error.is_none());
        assert!(cleared.skip_reason().is_none());
        assert_eq!(cleared.last_run_at, repaired.last_run_at);
        assert_eq!((cleared.run_count, cleared.failure_count), (4, 2));
        assert_eq!(cleared.updated_at, repaired.updated_at);
        // Even a stale sentinel snapshot cannot write a second time.
        assert!(scoped_schedule_admitted(dir.path(), &store, &repaired).await);
        assert!(!store.clear_scoped_schedule_skip(&stale.id).await.unwrap());
        assert_eq!(conn.query_row("SELECT count FROM status_writes", [], |r| r.get::<_, i64>(0)).unwrap(), 1);

        conn.execute("UPDATE cron_tasks SET last_status='skipped',last_error='another skip reason' WHERE id='legacy-new-york'", []).unwrap();
        let other = store.get(&stale.id).await.unwrap().unwrap();
        assert!(scoped_schedule_admitted(dir.path(), &store, &other).await);
        assert!(!store.clear_scoped_schedule_skip(&other.id).await.unwrap());
        let unchanged = store.get(&other.id).await.unwrap().unwrap();
        assert_eq!(serde_json::to_value(&unchanged).unwrap(), serde_json::to_value(&other).unwrap());
        assert_eq!(conn.query_row("SELECT count FROM status_writes", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
    }

}

#[cfg(test)]
mod delivery_chunk_tests {
    use super::*;

    #[tokio::test]
    async fn discord_cron_caps_at_fifteen_chunks_and_fixed_notice() {
        let provider = crate::test_channel_provider::TestChannelProvider::start().await;
        let sender = crate::channel_sender::DiscordSender {
            bot_token: provider.token.clone(), channel_id: "123456789".into(),
            user_id: String::new(), http: reqwest::Client::new(),
        };
        let body = "a".repeat(crate::channel_format::limits::DISCORD_MESSAGE * 20);
        send_cron_chunks(&sender, "discord", &body, "cap", Some("en")).await.unwrap();
        let requests = provider.requests();
        assert_eq!(requests.len(), 16);
        assert!(requests.iter().take(15).all(|r| r.body["content"] == "a".repeat(2000)));
        assert_eq!(requests[15].body["content"], crate::telegram_send::delivery_notice(Some("en"), false));
    }

    #[tokio::test]
    async fn discord_cron_over_2000_is_delivered_intact_in_chunks() {
        let provider = crate::test_channel_provider::TestChannelProvider::start().await;
        let home = tempfile::tempdir().unwrap();
        let task = CronTaskRow::new("cron-186".into(), "daily_report".into(), "worker".into(),
            "0 9 * * *".into(), "test".into());
        let sender = crate::channel_sender::DiscordSender {
            bot_token: provider.token.clone(), channel_id: "123456789".into(),
            user_id: String::new(), http: reqwest::Client::new(),
        };
        let body = prepare_cron_message(home.path(), &task, &"文🐈x".repeat(1500), &sender).await;
        send_cron_chunks(&sender, "discord", &body, &task.id, None).await.unwrap();
        let requests = provider.requests();
        assert!(requests.len() > 1);
        assert!(requests.iter().all(|r| r.body["content"].as_str().unwrap().chars().count() <= 2000));
        assert_eq!(requests.iter().map(|r| r.body["content"].as_str().unwrap()).collect::<String>(), body);
        assert!(!body.contains("truncated"));
    }
}
