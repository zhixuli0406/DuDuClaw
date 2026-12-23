//! Unified Heartbeat Scheduler — per-agent periodic wake-up system.
//!
//! Each agent's `HeartbeatConfig` controls:
//! - `enabled`: whether this agent participates in heartbeat
//! - `interval_seconds`: fixed interval between beats (fallback if no cron)
//! - `cron`: cron expression for fine-grained scheduling (takes precedence)
//! - `max_concurrent_runs`: concurrency cap per agent
//!
//! Evolution is driven exclusively by the prediction engine (Phase 1) and
//! GVU self-play loop (Phase 2). The heartbeat scheduler handles:
//! 1. Pending IPC/bus message polling
//! 2. Silence breaker — forces a reflection if no evolution trigger for too long
//! 3. Emitting `HeartbeatEvent` for monitoring

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use chrono::{self, Utc};
use cron::Schedule;
use duduclaw_core::types::HeartbeatConfig;
use duduclaw_core::autonomy_gate::{self, AutonomyPath};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;
use tokio::time;
use tracing::{debug, info, warn};

use crate::registry::{AgentRegistry, LoadedAgent};

// ── Public types ──────────────────────────────────────────────

/// Wall-clock unix seconds of the scheduler loop's most recent wake-up
/// (0 = the loop has not started yet). Written on every 30s tick and read by
/// the gateway `/healthz` staleness probe — unlike `HeartbeatStatus.last_run`
/// (last time an *agent* actually fired, `None` forever when all heartbeats
/// are disabled), this distinguishes "nothing due" from "scheduler dead".
pub static LAST_TICK_UNIX: std::sync::atomic::AtomicI64 =
    std::sync::atomic::AtomicI64::new(0);

/// Snapshot of one agent's heartbeat state, for monitoring / RPC.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeartbeatStatus {
    pub agent_id: String,
    pub enabled: bool,
    pub interval_seconds: u64,
    pub cron: String,
    /// IANA timezone for interpreting `cron` (empty = UTC, the legacy
    /// behaviour pre-v1.8.23).
    pub cron_timezone: String,
    pub last_run: Option<String>,
    pub next_run: Option<String>,
    pub total_runs: u64,
    pub active_runs: u32,
    pub max_concurrent: u32,
}

/// Event emitted each time a heartbeat fires (for broadcast / logging).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeartbeatEvent {
    pub agent_id: String,
    pub timestamp: String,
    pub actions: Vec<String>,
}

/// Emitted when an agent has gone `max_silence_hours` without any evolution
/// trigger.  The gateway subscribes to this channel and turns the event into
/// an actual forced reflection (writing to `prediction.db.evolution_events`
/// and optionally invoking the GVU loop).
///
/// The heartbeat scheduler used to handle silence detection by simply
/// resetting a timer and emitting a `warn!` — no evolution actually
/// happened. This event is the bridge from "we noticed silence" to "we did
/// something about it".
#[derive(Debug, Clone)]
pub struct SilenceBreakerEvent {
    pub agent_id: String,
    /// How long (in hours) the agent had been silent when this event fired.
    pub hours: f64,
    pub timestamp: chrono::DateTime<Utc>,
}

// ── Internal per-agent state ──────────────────────────────────

struct LiveAgent {
    agent_id: String,
    config: HeartbeatConfig,
    /// Max silence hours before forced reflection (from EvolutionConfig).
    max_silence_hours: f64,
    /// Master evolution kill-switch (`[evolution] enabled`). When `false`, the
    /// silence-breaker below stays inert — the previously-uncovered bypass path
    /// where an agent kept evolving despite evolution being switched off.
    evolution_enabled: bool,
    schedule: Option<Schedule>,
    /// Parsed `cron_timezone`. `None` means UTC (legacy). An invalid name in
    /// config (e.g. typo) resolves to `None` here and a single warn-level
    /// log line is emitted at load time — the cron continues to fire in UTC
    /// instead of going silent.
    cron_tz: Option<chrono_tz::Tz>,
    last_run: Option<chrono::DateTime<Utc>>,
    /// Timestamp of the last evolution trigger (from any source: prediction engine or silence breaker).
    last_evolution_trigger: Option<chrono::DateTime<Utc>>,
    total_runs: u64,
    active_runs: Arc<tokio::sync::Semaphore>,
}

/// Parse the `cron_timezone` field, logging a warning once when an IANA name
/// is present but invalid. Empty strings are the normal "use UTC" default
/// and are silent.
fn resolve_cron_tz(agent_id: &str, tz_name: &str) -> Option<chrono_tz::Tz> {
    let trimmed = tz_name.trim();
    if trimmed.is_empty() {
        return None;
    }
    match duduclaw_core::parse_timezone(trimmed) {
        Some(tz) => Some(tz),
        None => {
            warn!(
                agent = agent_id,
                cron_timezone = trimmed,
                "Unknown cron_timezone — falling back to UTC. Use an IANA name like \"Asia/Taipei\"."
            );
            None
        }
    }
}

impl LiveAgent {
    fn from_loaded(agent: &LoadedAgent) -> Self {
        let schedule = parse_cron(&agent.config.heartbeat.cron);
        let max = agent.config.heartbeat.max_concurrent_runs.max(1);
        let cron_tz = resolve_cron_tz(
            &agent.config.agent.name,
            &agent.config.heartbeat.cron_timezone,
        );
        Self {
            agent_id: agent.config.agent.name.clone(),
            config: agent.config.heartbeat.clone(),
            max_silence_hours: agent.config.evolution.max_silence_hours,
            evolution_enabled: agent.config.evolution.enabled,
            schedule,
            cron_tz,
            last_run: None,
            last_evolution_trigger: Some(Utc::now()), // prevent cold-start immediate trigger
            total_runs: 0,
            active_runs: Arc::new(tokio::sync::Semaphore::new(max as usize)),
        }
    }

    /// Determine whether this agent should fire now. When `cron_timezone`
    /// is set on the config, the cron expression is evaluated in that
    /// timezone's wall clock — so `"0 9 * * *"` with `cron_timezone =
    /// "Asia/Taipei"` fires at 09:00 Taipei every day, not 09:00 UTC.
    fn should_fire(&self, now: chrono::DateTime<Utc>) -> bool {
        if !self.config.enabled {
            return false;
        }

        // Cron takes precedence if present
        if let Some(sched) = &self.schedule {
            return duduclaw_core::should_fire_in_tz(
                sched, self.last_run, now, self.cron_tz,
            );
        }

        // Fallback: fixed interval
        match self.last_run {
            Some(last) => {
                let elapsed = now.signed_duration_since(last);
                let interval =
                    chrono::Duration::from_std(Duration::from_secs(self.config.interval_seconds))
                        .unwrap_or_default();
                elapsed >= interval
            }
            None => true,
        }
    }

    /// Compute the next expected fire time (for monitoring display).
    /// Returned as a UTC instant regardless of `cron_timezone` — callers
    /// format it for display.
    fn next_fire(&self) -> Option<chrono::DateTime<Utc>> {
        let anchor = self.last_run.unwrap_or_else(Utc::now);
        if let Some(sched) = &self.schedule {
            return match self.cron_tz {
                Some(tz) => sched
                    .after(&anchor.with_timezone(&tz))
                    .next()
                    .map(|dt| dt.with_timezone(&Utc)),
                None => sched.after(&anchor).next(),
            };
        }
        Some(anchor + chrono::Duration::seconds(self.config.interval_seconds as i64))
    }

}

// ── HeartbeatScheduler ────────────────────────────────────────

/// Unified heartbeat scheduler: reads agent configs from the registry,
/// fires per-agent heartbeats, and drives evolution reflections.
/// Maximum total concurrent evolution subprocesses across all agents (BE-H5).
const MAX_GLOBAL_CONCURRENT: usize = 8;

/// Called right before the proactive check spawns the agent's CLI on the host,
/// with `(home_dir, agent_id, sandbox_enabled)` from the agent config the check
/// already loaded. The gateway wires it to `task_sandbox::note_not_applied`
/// (`path = "proactive"`) so a sandbox-enabled employee's host run is never
/// silent; this crate cannot reach the gateway's task sandbox itself.
pub type HostRunNotice = Arc<dyn Fn(&Path, &str, bool) + Send + Sync>;

/// Gateway-supplied employee budget gate; runs before any proactive model spawn.
pub type BudgetGate = Arc<dyn Fn(PathBuf, PathBuf, String) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send>> + Send + Sync>;

/// The gateway owns protected heartbeat authority and runtime dispatch. Passing
/// content here never grants permission; the callback verifies the stored owner
/// approval before the isolated runtime can reserve a run.
pub type ProtectedProactiveInvoker = Arc<dyn Fn(PathBuf, String, String, serde_json::Value)
    -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send>> + Send + Sync>;
static PROTECTED_PROACTIVE: std::sync::OnceLock<ProtectedProactiveInvoker> = std::sync::OnceLock::new();

pub fn install_protected_proactive_invoker(invoker: ProtectedProactiveInvoker) -> Result<(), String> {
    PROTECTED_PROACTIVE.set(invoker).map_err(|_| "protected heartbeat invoker already installed".into())
}

pub struct HeartbeatScheduler {
    home_dir: PathBuf,
    registry: Arc<RwLock<AgentRegistry>>,
    agents: Arc<RwLock<HashMap<String, LiveAgent>>>,
    running: Arc<AtomicBool>,
    /// Global concurrency limiter for evolution subprocesses.
    global_semaphore: Arc<tokio::sync::Semaphore>,
    /// Per-agent proactive rate limiting state (shared across heartbeat cycles).
    proactive_states: Arc<tokio::sync::Mutex<HashMap<String, crate::proactive::ProactiveState>>>,
    /// Optional channel for forwarding [`SilenceBreakerEvent`]s to the gateway.
    /// `None` means silence-breaker events stay informational (warn-only).
    silence_tx: Option<tokio::sync::mpsc::UnboundedSender<SilenceBreakerEvent>>,
    /// U1 natural-timing deferral state (silence breaker + proactive checks).
    /// In-memory only — restart merely restarts the 6h deferral cap clock.
    timing_deferrals: Arc<crate::proactive_timing::DeferralLedger>,
    /// See [`HostRunNotice`]. `None` (tests, standalone use) ⇒ no notice.
    host_run_notice: Option<HostRunNotice>,
    // Without a gateway callback, proactive model execution is refused.
    budget_gate: Option<BudgetGate>,
}

impl HeartbeatScheduler {
    pub fn new(home_dir: PathBuf, registry: Arc<RwLock<AgentRegistry>>) -> Self {
        Self {
            home_dir,
            registry,
            agents: Arc::new(RwLock::new(HashMap::new())),
            running: Arc::new(AtomicBool::new(false)),
            global_semaphore: Arc::new(tokio::sync::Semaphore::new(MAX_GLOBAL_CONCURRENT)),
            proactive_states: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            silence_tx: None,
            timing_deferrals: Arc::new(crate::proactive_timing::DeferralLedger::new()),
            host_run_notice: None,
            budget_gate: None,
        }
    }

    pub fn with_budget_gate(mut self, gate: BudgetGate) -> Self {
        self.budget_gate = Some(gate);
        self
    }

    /// Builder: install the [`HostRunNotice`] the proactive check calls before
    /// it spawns the agent's CLI on the host.
    pub fn with_host_run_notice(mut self, notice: HostRunNotice) -> Self {
        self.host_run_notice = Some(notice);
        self
    }

    /// Builder: install a channel that receives [`SilenceBreakerEvent`]s. Gateway
    /// uses this to wire silence breaker → forced reflection.
    pub fn with_silence_tx(
        mut self,
        tx: tokio::sync::mpsc::UnboundedSender<SilenceBreakerEvent>,
    ) -> Self {
        self.silence_tx = Some(tx);
        self
    }

    /// Sync internal state with the registry (picks up new/removed/changed agents).
    /// Avoids nested locks by collecting data from registry first, then updating agents.
    async fn sync_from_registry(&self) {
        // Step 1: Read registry and collect all data (release reg lock immediately)
        let snapshot: Vec<LoadedAgent> = {
            let reg = self.registry.read().await;
            reg.list().iter().map(|a| (*a).clone()).collect()
        }; // reg lock released here

        // Step 2: Now take agents write lock (no nested locks)
        let mut agents = self.agents.write().await;

        let current_names: Vec<String> = snapshot.iter().map(|a| a.config.agent.name.clone()).collect();
        agents.retain(|name, _| current_names.contains(name));

        for la in &snapshot {
            // Only operational employees participate; Paused must also stop heartbeat.
            if !la.config.agent.status.is_operational() {
                agents.remove(&la.config.agent.name);
                continue;
            }

            if let Some(existing) = agents.get_mut(&la.config.agent.name) {
                existing.config = la.config.heartbeat.clone();
                existing.max_silence_hours = la.config.evolution.max_silence_hours;
                existing.evolution_enabled = la.config.evolution.enabled;
                existing.schedule = parse_cron(&la.config.heartbeat.cron);
                existing.cron_tz = resolve_cron_tz(
                    &la.config.agent.name,
                    &la.config.heartbeat.cron_timezone,
                );
            } else {
                agents.insert(la.config.agent.name.clone(), LiveAgent::from_loaded(la));
            }
        }

        info!(
            active = agents.values().filter(|a| a.config.enabled).count(),
            total = agents.len(),
            "Heartbeat registry synced"
        );
    }

    /// Query the current heartbeat status for all agents.
    pub async fn status(&self) -> Vec<HeartbeatStatus> {
        let agents = self.agents.read().await;
        agents
            .values()
            .map(|a| HeartbeatStatus {
                agent_id: a.agent_id.clone(),
                enabled: a.config.enabled,
                interval_seconds: a.config.interval_seconds,
                cron: a.config.cron.clone(),
                cron_timezone: a.config.cron_timezone.clone(),
                last_run: a.last_run.map(|t| t.to_rfc3339()),
                next_run: a.next_fire().map(|t| t.to_rfc3339()),
                total_runs: a.total_runs,
                active_runs: a.config.max_concurrent_runs.max(1)
                    .saturating_sub(a.active_runs.available_permits().min(u32::MAX as usize) as u32),
                max_concurrent: a.config.max_concurrent_runs.max(1),
            })
            .collect()
    }

    /// Manually trigger a heartbeat for a specific agent (on-demand).
    pub async fn trigger(&self, agent_id: &str) -> bool {
        let mut agents = self.agents.write().await;
        if let Some(agent) = agents.get_mut(agent_id) {
            agent.last_run = Some(Utc::now());
            agent.total_runs += 1;
            let home = self.home_dir.clone();
            let aid = agent.agent_id.clone();
            let sem = agent.active_runs.clone();
            let ps = self.proactive_states.clone();
            let timing = self.timing_deferrals.clone();
            let notice = self.host_run_notice.clone();
            let budget_gate = self.budget_gate.clone();
            tokio::spawn(async move {
                execute_heartbeat(&home, &aid, &sem, &ps, &timing, notice.as_ref(), budget_gate.as_ref()).await;
            });
            true
        } else {
            false
        }
    }

    /// Start the main scheduler loop. Checks every 30 seconds.
    /// Syncs from registry every 5 minutes to pick up config changes.
    pub async fn run(self: Arc<Self>) {
        self.running.store(true, Ordering::SeqCst);
        LAST_TICK_UNIX.store(Utc::now().timestamp(), Ordering::Relaxed);
        self.sync_from_registry().await;
        info!("Heartbeat scheduler started");

        let mut tick: u64 = 0;
        while self.running.load(Ordering::SeqCst) {
            // Wait before first check (give bots time to start)
            time::sleep(Duration::from_secs(30)).await;
            tick += 1;
            LAST_TICK_UNIX.store(Utc::now().timestamp(), Ordering::Relaxed);

            // Re-sync from registry every 5 minutes (10 * 30s)
            if tick.is_multiple_of(10) {
                self.sync_from_registry().await;
            }

            let now = Utc::now();

            // ── Task board pull (runs for ALL agents regardless of heartbeat.enabled) ──
            //
            // The task board is a scheduler-level concern, not a per-agent
            // evolution concern: even agents with `heartbeat.enabled = false`
            // (the default for most agents) still need to be woken up when
            // work is assigned to them on the board. Without this, the
            // Multica "Agent-as-teammate" design degenerates to "agents only
            // act when a channel message arrives" — exactly the failure
            // mode observed at 12:27 2026-04-28 with 26 unrouted tasks.
            //
            // Throttled per agent to 1 pull per 60s so a 30s scheduler tick
            // doesn't double-fire.
            let pull_targets: Vec<(PathBuf, String)> = {
                let agents = self.agents.read().await;
                agents
                    .values()
                    .map(|a| (self.home_dir.clone(), a.agent_id.clone()))
                    .collect()
            };
            for (home, aid) in pull_targets {
                tokio::spawn(async move {
                    let result = poll_assigned_tasks(&home, &aid).await;
                    note_task_board_poll(&home, &aid, &result);
                });
            }

            // Collect tasks to spawn while holding the lock, then release before spawning
            let mut to_spawn: Vec<(PathBuf, String, Arc<tokio::sync::Semaphore>)> = Vec::new();
            // Silence-threshold crossings detected this tick. The actual
            // send/defer decision + commit happens AFTER the lock is released
            // (the U1 timing gate reads sessions.db — no I/O under the lock).
            let mut silence_candidates: Vec<(String, f64)> = Vec::new();
            {
                let mut agents = self.agents.write().await;
                for agent in agents.values_mut() {
                    if !agent.config.enabled
                        || autonomy_gate::check(&self.home_dir, &agent.agent_id, AutonomyPath::Heartbeat).is_err()
                    {
                        continue;
                    }

                    // ── Silence breaker (detection only) ──
                    // Master evolution kill-switch gate: when `[evolution]
                    // enabled = false`, this agent's autonomous evolution is
                    // frozen, so the silence-breaker must NOT fire (this was a
                    // bypass path — the client-reported "evolution kept running
                    // after I turned it off" bug). Bus polling below is a
                    // separate, non-evolution concern and still runs regardless.
                    //
                    // U1 (arXiv:2602.00880 / 2509.24073): crossing the
                    // threshold no longer means "fire now" — it means "fire at
                    // the next natural moment". We only collect the candidate
                    // here; `last_evolution_trigger` stays untouched until the
                    // timing gate approves the send, so a deferred event is
                    // simply re-detected on the next 30s tick (the tick loop
                    // itself is the rescheduler — no separate timer needed).
                    if agent.evolution_enabled {
                        let hours_since_last = agent
                            .last_evolution_trigger
                            .map(|t| now.signed_duration_since(t).num_minutes() as f64 / 60.0)
                            .unwrap_or(agent.max_silence_hours + 1.0);

                        if hours_since_last > agent.max_silence_hours {
                            silence_candidates.push((agent.agent_id.clone(), hours_since_last));
                        }
                    }

                    // ── Normal heartbeat: bus polling ──
                    if !agent.should_fire(now) {
                        continue;
                    }
                    if agent.active_runs.available_permits() == 0 {
                        debug!(agent = %agent.agent_id, "Heartbeat skipped: max concurrent runs reached");
                        continue;
                    }

                    info!(agent = %agent.agent_id, run = agent.total_runs + 1, "Heartbeat firing");
                    agent.last_run = Some(now);
                    agent.total_runs += 1;

                    to_spawn.push((
                        self.home_dir.clone(),
                        agent.agent_id.clone(),
                        agent.active_runs.clone(),
                    ));
                }
            } // write lock released here

            // ── Silence breaker: natural-timing gate + commit (U1) ──
            //
            // Runs without the agents lock: the gate reads sessions.db
            // (read-only). `SendDecision::Defer` leaves the agent's
            // `last_evolution_trigger` untouched, so the next 30s tick
            // re-detects and re-evaluates; the gate's ledger caps total
            // deferral at 6h, after which the event fires regardless. With
            // `[proactive] natural_timing = false` (kill switch) the gate
            // returns SendNow unconditionally — identical to pre-U1 behaviour.
            for (aid, hours) in silence_candidates {
                if autonomy_gate::check(&self.home_dir, &aid, AutonomyPath::Heartbeat).is_err() {
                    continue;
                }
                let key = format!("silence:{aid}");
                let decision = crate::proactive_timing::gate_keyed_send(
                    &self.home_dir,
                    &aid,
                    None,
                    &key,
                    &self.timing_deferrals,
                    now,
                    "silence-breaker",
                )
                .await;
                if let crate::proactive_timing::SendDecision::Defer { until, reason } = decision {
                    info!(
                        agent = %aid,
                        until = %until.to_rfc3339(),
                        reason = %reason,
                        "Silence breaker deferred to natural moment"
                    );
                    continue;
                }

                // Commit: re-acquire the lock, reset the timer, emit the event.
                let mut agents = self.agents.write().await;
                let Some(agent) = agents.get_mut(&aid) else {
                    continue; // agent removed between detection and commit
                };
                warn!(
                    agent = %agent.agent_id,
                    hours = format!("{hours:.1}"),
                    "Silence breaker: no evolution trigger for too long"
                );
                // Reset the timer first so a slow downstream consumer
                // can't cause us to fire repeatedly.
                agent.last_evolution_trigger = Some(now);
                // Forward to the gateway if a channel is wired up. Use
                // `try_send`-style fail-fast: if the receiver is gone
                // we don't want to block the scheduler.
                if let Some(tx) = self.silence_tx.as_ref() {
                    let event = SilenceBreakerEvent {
                        agent_id: agent.agent_id.clone(),
                        hours,
                        timestamp: now,
                    };
                    if let Err(e) = tx.send(event) {
                        debug!(
                            agent = %agent.agent_id,
                            "Silence breaker channel closed: {e}"
                        );
                    }
                }
            }

            // Now spawn tasks without holding any lock
            for (home, aid, sem) in to_spawn {
                let global_sem = self.global_semaphore.clone();
                let proactive_states = self.proactive_states.clone();
                let timing = self.timing_deferrals.clone();
                let notice = self.host_run_notice.clone();
                let budget_gate = self.budget_gate.clone();
                tokio::spawn(async move {
                    let _global_permit = match global_sem.acquire().await {
                        Ok(p) => p,
                        Err(_) => return,
                    };
                    execute_heartbeat(&home, &aid, &sem, &proactive_states, &timing, notice.as_ref(), budget_gate.as_ref())
                        .await;
                });
            }
        }

        warn!("Heartbeat scheduler stopped");
    }

    /// Stop the scheduler.
    pub fn stop(&self) {
        info!("Stopping heartbeat scheduler");
        self.running.store(false, Ordering::SeqCst);
    }
}

// ── Heartbeat execution ───────────────────────────────────────

/// Execute a single heartbeat cycle for one agent.
///
/// 1. Bus polling (existing): check for pending inter-agent messages
/// 2. Task board pull (new): scan tasks.db for `todo`/stalled `in_progress`
///    rows assigned to this agent and enqueue a wake-up message — closes the
///    "Multica task board exists but agents never claim from it" gap where
///    agents only ever ran when a channel message arrived.
/// 3. Proactive check: if PROACTIVE.md exists, execute checks and route results
async fn execute_heartbeat(
    home_dir: &Path,
    agent_id: &str,
    semaphore: &tokio::sync::Semaphore,
    proactive_states: &tokio::sync::Mutex<HashMap<String, crate::proactive::ProactiveState>>,
    timing_deferrals: &crate::proactive_timing::DeferralLedger,
    host_run_notice: Option<&HostRunNotice>,
    budget_gate: Option<&BudgetGate>,
) {
    if autonomy_gate::check(home_dir, agent_id, AutonomyPath::Heartbeat).is_err() {
        return;
    }
    let _permit = match semaphore.try_acquire() {
        Ok(p) => p,
        Err(_) => {
            warn!(agent = agent_id, "Heartbeat concurrency limit reached, skipping");
            return;
        }
    };

    info!(agent = agent_id, "Heartbeat cycle start");

    // ── Bus polling (existing) ──
    let pending = count_pending_bus_messages(home_dir, agent_id).await;
    if pending > 0 {
        info!(agent = agent_id, pending, "Agent has pending bus messages");
    }

    // Note: Task board pull (`poll_assigned_tasks`) is invoked from
    // `HeartbeatScheduler::run` directly so it covers agents with
    // `heartbeat.enabled = false` too — see the comment block there.

    // ── SOUL.md integrity check (added 2026-05-20) ──
    //
    // `soul_guard::check_soul_integrity` was previously only called by the
    // `duduclaw test <agent>` CLI command. That meant any drift between
    // SOUL.md and the stored hash — whether legitimate (failed
    // `agent_update_soul` hash refresh) or malicious (out-of-band tampering) —
    // sat silently until an operator manually ran the red-team test.
    //
    // Wiring it into the heartbeat means drift surfaces in the gateway log
    // within one heartbeat interval (default 1h). We log at WARN and append a
    // `_soul_integrity_drift` audit row so operators can grep / alert on it.
    // No automatic recovery — that's a policy decision that needs human input
    // (was the change intentional? rollback or accept?).
    check_soul_integrity_with_audit(home_dir, agent_id).await;
    // INSTRUCTIONS.md reaches every prompt too: same baseline, same audit
    // shape (`_instructions_integrity_drift`); the first check establishes it.
    for doc in [
        duduclaw_security::soul_guard::ProtectedDoc::Instructions,
        duduclaw_security::soul_guard::ProtectedDoc::Identity,
        duduclaw_security::soul_guard::ProtectedDoc::User,
    ] {
        check_profile_integrity_with_audit(home_dir, agent_id, doc).await;
    }

    // ── Proactive check (new) ──
    execute_proactive_check(home_dir, agent_id, proactive_states, timing_deferrals, host_run_notice, budget_gate)
        .await;

    info!(agent = agent_id, "Heartbeat cycle complete");
}

/// Run `soul_guard::check_soul_integrity` and surface drift via WARN log +
/// audit row. Pure side-effect; the result is reported but not acted upon.
async fn check_soul_integrity_with_audit(home_dir: &Path, agent_id: &str) {
    let agent_dir = home_dir.join("agents").join(agent_id);
    if !agent_dir.join("SOUL.md").exists() {
        // Agent without SOUL.md — nothing to check. Don't warn; this is the
        // documented configuration for stub agents.
        return;
    }

    // Run on a blocking thread — `check_soul_integrity` does sync file I/O
    // and SHA-256. The work is tiny but we avoid blocking the heartbeat
    // executor in case the agent directory is on a slow disk.
    let agent_dir_owned = agent_dir.clone();
    let agent_id_owned = agent_id.to_string();
    let result = match tokio::task::spawn_blocking(move || {
        duduclaw_security::soul_guard::check_soul_integrity(&agent_id_owned, &agent_dir_owned)
    })
    .await
    {
        Ok(r) => r,
        Err(e) => {
            warn!(agent = agent_id, "SOUL integrity check task panicked: {e}");
            return;
        }
    };

    if result.intact {
        debug!(agent = agent_id, "SOUL.md integrity OK");
        return;
    }

    // Once per drifted content, not on every heartbeat.
    if !duduclaw_security::soul_guard::should_report_drift(
        duduclaw_security::soul_guard::ProtectedDoc::Soul,
        &agent_dir,
        &result.current_hash,
    ) {
        return;
    }

    warn!(
        agent = agent_id,
        current_hash = %result.current_hash,
        expected_hash = %result.expected_hash,
        "SOUL.md integrity drift detected: {}",
        result.message,
    );

    // Audit so external alerting can pick it up without grepping logs.
    duduclaw_security::audit::append_tool_call(
        home_dir,
        agent_id,
        "_soul_integrity_drift",
        &format!(
            "drift: current={}, expected={}, msg={}",
            &result.current_hash.chars().take(16).collect::<String>(),
            &result.expected_hash.chars().take(16).collect::<String>(),
            result.message,
        ),
        false,
    );
}

/// Check every other operator-owned prompt file with its own baseline.
async fn check_profile_integrity_with_audit(
    home_dir: &Path,
    agent_id: &str,
    doc: duduclaw_security::soul_guard::ProtectedDoc,
) {
    use duduclaw_security::soul_guard::check_doc_integrity;
    let agent_dir = home_dir.join("agents").join(agent_id);
    if !agent_dir.join(doc.file_name()).exists() {
        return;
    }
    let id = agent_id.to_string();
    let result = match tokio::task::spawn_blocking(move || {
        check_doc_integrity(doc, &id, &agent_dir)
    })
    .await
    {
        Ok(r) => r,
        Err(e) => {
            warn!(agent = agent_id, file = doc.file_name(), "Profile integrity check task panicked: {e}");
            return;
        }
    };
    if result.intact {
        return;
    }
    let dir = home_dir.join("agents").join(agent_id);
    if !duduclaw_security::soul_guard::should_report_drift(doc, &dir, &result.current_hash) {
        return; // already reported for this content
    }
    warn!(agent = agent_id, file = doc.file_name(), "Profile integrity drift detected: {}", result.message);
    duduclaw_security::audit::append_tool_call(
        home_dir,
        agent_id,
        &format!("_{}_integrity_drift", doc.file_name().trim_end_matches(".md").to_ascii_lowercase()),
        &format!(
            "drift: current={}, expected={}, msg={}",
            result.current_hash.chars().take(16).collect::<String>(),
            result.expected_hash.chars().take(16).collect::<String>(),
            result.message,
        ),
        false,
    );
}

/// Poll `tasks.db` for work assigned to this agent and enqueue a wake-up
/// message into `message_queue.db`. The dispatcher's existing 5-second poll
/// loop will then route the message to the agent through the same code path
/// channel messages use.
///
/// Two trigger conditions:
///   1. **Highest-priority `todo`** task assigned to this agent — pulls one
///      per heartbeat to avoid stampedes. The agent is told to use
///      `tasks_claim` to formally take ownership.
///   2. **Stalled `in_progress`** task — `updated_at` older than 30 min.
///      The agent is asked to either resume work or surface a blocker.
///
/// We track which (task_id, kind) pairs have been nudged in `tasks.db`'s
/// `metadata` field of an injected `activity` row, so a single backlog item
/// doesn't generate one wake-up per heartbeat tick. Cooldown: 1 hour.
/// Consecutive failures before the task-board pull is reported in the
/// Activity Feed (P2-A fourth review L4-1).
const TASK_BOARD_FAILURE_REPORT_AFTER: u32 = 3;

/// Per (home, agent): consecutive failures, and whether this process already
/// reported the outage in the Activity Feed.
fn task_board_failures() -> &'static std::sync::Mutex<HashMap<(PathBuf, String), (u32, bool)>> {
    static MAP: std::sync::OnceLock<std::sync::Mutex<HashMap<(PathBuf, String), (u32, bool)>>> =
        std::sync::OnceLock::new();
    MAP.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

/// P2-A L4-1: a failing task-board pull is a `warn!` every time, and after
/// [`TASK_BOARD_FAILURE_REPORT_AFTER`] failures in a row one Activity Feed
/// row per employee per process says the employee's task-board wake-ups
/// have stopped and why. A success resets the streak.
fn note_task_board_poll(home: &Path, agent: &str, result: &Result<(), String>) {
    let key = (home.to_path_buf(), agent.to_string());
    let Ok(mut map) = task_board_failures().lock() else { return };
    let entry = map.entry(key).or_insert((0, false));
    let Err(e) = result else {
        entry.0 = 0;
        return;
    };
    entry.0 = entry.0.saturating_add(1);
    warn!(agent = %agent, failures = entry.0, error = %e, "Task board poll failed");
    if entry.0 >= TASK_BOARD_FAILURE_REPORT_AFTER && !entry.1 {
        entry.1 = true;
        let summary = format!(
            "{agent} 的任務看板喚醒連續 {} 次失敗，待辦任務暫時不會被叫醒：{}",
            entry.0,
            duduclaw_core::truncate_chars(e, 200)
        );
        if let Err(write_err) = append_task_board_activity(home, agent, &summary) {
            warn!(agent = %agent, error = %write_err, "could not record the task-board outage");
        }
    }
}

fn append_task_board_activity(home: &Path, agent: &str, summary: &str) -> Result<(), String> {
    let conn = rusqlite::Connection::open(home.join("tasks.db")).map_err(|e| e.to_string())?;
    conn.busy_timeout(std::time::Duration::from_secs(5))
        .map_err(|e| e.to_string())?;
    conn.execute(
        "INSERT INTO activity (id, event_type, agent_id, task_id, summary, timestamp, metadata)
         VALUES (?1, 'heartbeat.task_board_unavailable', ?2, NULL, ?3, ?4, NULL)",
        rusqlite::params![
            uuid::Uuid::new_v4().to_string(),
            agent,
            summary,
            chrono::Utc::now().to_rfc3339()
        ],
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

async fn poll_assigned_tasks(home_dir: &Path, agent_id: &str) -> Result<(), String> {
    if autonomy_gate::check(home_dir, agent_id, AutonomyPath::Heartbeat).is_err() {
        return Ok(());
    }
    let tasks_db = home_dir.join("tasks.db");
    let queue_db = home_dir.join("message_queue.db");
    if !tasks_db.exists() || !queue_db.exists() {
        return Ok(());
    }

    // Validate agent_id (defense in depth — same checks as proactive).
    if agent_id.contains("..")
        || agent_id.contains('/')
        || agent_id.contains('\\')
        || agent_id.contains('\0')
    {
        return Err("invalid agent_id".into());
    }

    let agent = agent_id.to_string();
    let tasks_path = tasks_db.clone();
    let queue_path = queue_db.clone();
    let home = home_dir.to_path_buf();

    // All sqlite I/O on a blocking thread — rusqlite is sync.
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        // W3-1 (D5): a task whose conversation a human has taken over must not
        // generate a wake-up. The wake-up itself is internal, but the agent it
        // wakes answers into that same conversation — which is exactly the
        // "the AI suddenly speaks up again" failure. Skipped, never queued:
        // the row stays on the board and the next tick after the handback
        // nudges it unchanged.
        let paused = |channel: Option<String>, chat: Option<String>| -> bool {
            match (channel, chat) {
                (Some(ch), Some(cid)) => {
                    duduclaw_core::takeover_state::is_target_paused(&home, &ch, &cid)
                }
                _ => false,
            }
        };
        let tdb = rusqlite::Connection::open(&tasks_path)
            .map_err(|e| format!("open tasks.db: {e}"))?;
        tdb.busy_timeout(std::time::Duration::from_secs(5))
            .map_err(|e| format!("set busy_timeout: {e}"))?;

        // Legacy stores have no kind column. Once present, only the explicit
        // ordinary-worker kinds may wake this scheduler; unknown kinds deny.
        let (has_kind, has_principal) = {
            let mut columns = tdb.prepare("PRAGMA table_info(tasks)").map_err(|e| e.to_string())?;
            let names = columns.query_map([], |row| row.get::<_,String>(1)).map_err(|e| e.to_string())?
                .collect::<std::result::Result<Vec<_>,_>>().map_err(|e| e.to_string())?;
            (names.iter().any(|name| name == "kind"),
             names.iter().any(|name| name == "on_behalf_of"))
        };
        let kind_gate = if has_kind { "AND kind IN ('task','goal')" } else { "" };
        // P2-A M3-5: tasks inside a stopped tree are excluded in the query
        // itself, so a stopped member at the top of the ordering cannot hide
        // the employee's other work. `None` => the stop table cannot be read:
        // skip this pass (fail closed, retried on the next tick).
        let Some(has_stops) = stop_table_present(&tdb) else {
            warn!(agent = %agent, "Heartbeat: stop records unreadable — task-board wake-up skipped this pass");
            return Ok(());
        };
        let stall_filter =
            format!("assigned_to = ?1 AND status = 'in_progress' AND updated_at < ?2 {kind_gate}");

        // Highest-priority unstarted task for this agent. `pending` = durable
        // dispatch-engine tasks awaiting a claim — without it here they are
        // never surfaced to anyone (MED finding, 2026-07 review).
        // Goal-mode tasks are driven by the gateway's goal loop driver
        // (`goal_loop.rs`), which dispatches them without the 1-hour cooldown so
        // the Generator-Verifier retry loop stays tight. Excluding them here
        // avoids a double nudge (goal loop + heartbeat) on the same task; the
        // heartbeat pull remains the fallback wake-up for ordinary tasks.
        let todo: Option<(String, String, String)> = tdb
            .query_row(
                &todo_query(has_stops, kind_gate),
                rusqlite::params![&agent],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, Option<String>>(4)?,
                    ))
                },
            )
            .optional()
            .map_err(|e| format!("query todo: {e}"))?
            .and_then(|(id, title, priority, ch, cid)| {
                if paused(ch, cid) {
                    info!(agent = %agent, task_id = %id, "Heartbeat: todo wake-up skipped — a human is handling this conversation");
                    None
                } else {
                    Some((id, title, priority))
                }
            });

        // Stalled in_progress: updated_at > 30 minutes ago.
        let stall_cutoff = (chrono::Utc::now() - chrono::Duration::minutes(30)).to_rfc3339();
        let stalled: Option<(String, String)> = tdb
            .query_row(
                &format!("{} SELECT id, title, source_channel, source_chat_id FROM tasks
                 WHERE {stall_filter} {}
                 ORDER BY updated_at ASC
                 LIMIT 1",
                    stop_exclusion_cte(has_stops, &stall_filter),
                    stop_exclusion_filter(has_stops)
                ),
                rusqlite::params![&agent, stall_cutoff],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                    ))
                },
            )
            .optional()
            .map_err(|e| format!("query stalled: {e}"))?
            .and_then(|(id, title, ch, cid)| {
                if paused(ch, cid) {
                    info!(agent = %agent, task_id = %id, "Heartbeat: stall wake-up skipped — a human is handling this conversation");
                    None
                } else {
                    Some((id, title))
                }
            });
        // The person each task was handed over for (gateway-written
        // `tasks.on_behalf_of`); the wake-up's run works for them.
        let todo_principal = todo.as_ref()
            .map(|(id, _, _)| task_principal(&tdb, id, has_principal)).transpose()?.flatten();
        let stalled_principal = stalled.as_ref()
            .map(|(id, _)| task_principal(&tdb, id, has_principal)).transpose()?.flatten();
        drop(tdb);

        if todo.is_none() && stalled.is_none() {
            return Ok(());
        }

        let qdb = rusqlite::Connection::open(&queue_path)
            .map_err(|e| format!("open message_queue.db: {e}"))?;
        qdb.busy_timeout(std::time::Duration::from_secs(5))
            .map_err(|e| format!("set busy_timeout: {e}"))?;

        // Cooldown gate: skip if the same kind of nudge was sent to this
        // agent within the last hour. We use the `payload` LIKE marker on
        // existing pending/acked rows so there's no extra schema.
        let cooldown_cutoff = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
        ensure_queue_principal_column(&qdb);

        if let Some((task_id, title, priority)) = todo {
            let marker = format!("[heartbeat-pull task_id={task_id}]");
            let already: i64 = qdb
                .query_row(
                    "SELECT COUNT(*) FROM message_queue
                     WHERE target = ?1 AND payload LIKE ?2 AND created_at > ?3",
                    rusqlite::params![&agent, format!("%{marker}%"), &cooldown_cutoff],
                    |row| row.get(0),
                )
                .unwrap_or(0);
            if already == 0 {
                let id = uuid::Uuid::new_v4().to_string();
                let now = chrono::Utc::now().to_rfc3339();
                let payload = task_pull_prompt(&task_id, &title, &priority);
                qdb.execute(
                    "INSERT INTO message_queue \
                     (id, sender, target, payload, status, retry_count, delegation_depth, \
                      sender_agent, origin_agent, created_at, on_behalf_of) \
                     VALUES (?1, 'heartbeat-scheduler', ?2, ?3, 'pending', 0, 0, \
                      'heartbeat', 'heartbeat', ?4, ?5)",
                    rusqlite::params![&id, &agent, &payload, &now, &todo_principal],
                )
                .map_err(|e| format!("enqueue todo wake-up: {e}"))?;
                info!(
                    agent = %agent,
                    task_id = %task_id,
                    priority = %priority,
                    "Heartbeat: enqueued todo wake-up"
                );
            }
        }

        if let Some((task_id, title)) = stalled {
            let marker = format!("[heartbeat-stall task_id={task_id}]");
            let already: i64 = qdb
                .query_row(
                    "SELECT COUNT(*) FROM message_queue
                     WHERE target = ?1 AND payload LIKE ?2 AND created_at > ?3",
                    rusqlite::params![&agent, format!("%{marker}%"), &cooldown_cutoff],
                    |row| row.get(0),
                )
                .unwrap_or(0);
            if already == 0 {
                let id = uuid::Uuid::new_v4().to_string();
                let now = chrono::Utc::now().to_rfc3339();
                let payload = task_stall_prompt(&task_id, &title);
                qdb.execute(
                    "INSERT INTO message_queue \
                     (id, sender, target, payload, status, retry_count, delegation_depth, \
                      sender_agent, origin_agent, created_at, on_behalf_of) \
                     VALUES (?1, 'heartbeat-scheduler', ?2, ?3, 'pending', 0, 0, \
                      'heartbeat', 'heartbeat', ?4, ?5)",
                    rusqlite::params![&id, &agent, &payload, &now, &stalled_principal],
                )
                .map_err(|e| format!("enqueue stall wake-up: {e}"))?;
                info!(
                    agent = %agent,
                    task_id = %task_id,
                    "Heartbeat: enqueued stalled-task wake-up"
                );
            }
        }

        Ok(())
    })
    .await
    .map_err(|e| format!("spawn_blocking: {e}"))?
}

/// `tasks.on_behalf_of` of one task: the person it was handed over for,
/// written by the gateway when the task was created. `None` on a store
/// without the column or an empty value. A lookup/type error skips the pass
/// instead of converting someone's work into an employee-owned wake-up.
/// The dispatcher validates non-empty values before any run uses them.
fn task_principal(tdb: &rusqlite::Connection, task_id: &str, has_principal: bool) -> Result<Option<String>, String> {
    if !has_principal {
        return Ok(None);
    }
    tdb.query_row(
        "SELECT on_behalf_of FROM tasks WHERE id = ?1",
        rusqlite::params![task_id],
        |row| row.get::<_, Option<String>>(0),
    )
    .map(|v| v.filter(|v| !v.trim().is_empty()))
    .map_err(|e| format!("read task principal: {e}"))
}

/// The gateway adds `message_queue.on_behalf_of` at start; add it here too
/// so a wake-up written before that migration ran still has the column
/// ("duplicate column" is the normal case and ignored).
fn ensure_queue_principal_column(qdb: &rusqlite::Connection) {
    let _ = qdb.execute("ALTER TABLE message_queue ADD COLUMN on_behalf_of TEXT", []);
}

/// Execute proactive checks for an agent if PROACTIVE.md exists and conditions allow.
fn proactive_command(
    claude_path: &str, prompt_path: &std::path::Path, agent_dir: &std::path::Path,
    max_turns: u32, capabilities: &duduclaw_core::types::CapabilitiesConfig,
) -> tokio::process::Command {
    let max_turns_str = max_turns.to_string();
    let mut cmd = duduclaw_core::platform::async_command_for(claude_path);
    duduclaw_core::ns_guard::guard_command(&mut cmd);
    cmd.arg("--print")
        .args(["--system-prompt-file", &prompt_path.to_string_lossy()])
        .args(["--max-turns", &max_turns_str])
        .args(["-p", "Execute the proactive checks now."])
        .current_dir(agent_dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    // Read-only explore lane (2026-10): a proactive check is
    // background exploration, so it gets read-only tools only. The
    // built-in surface is narrowed to `EXPLORE_LANE_BUILTIN_TOOLS`
    // (minus the employee's own `denied_tools`; an allowlist can only
    // remove more, never add Write/Edit/Bash back), and
    // `DUDUCLAW_LANE=explore` reaches the DuDuClaw MCP server through
    // the CLI's inherited environment (the `.mcp.json` entry does not
    // set the variable, so nothing overrides it), where `tools/list`
    // shows only `read` / `draft` tools and every other call is
    // refused. A notification the check wants to send is still
    // delivered by this function from the reply, not by a tool.
    let explore_tools: Vec<String> = capabilities
        .minimal_builtin_tools(duduclaw_core::tool_effect::EXPLORE_LANE_BUILTIN_TOOLS)
        .into_iter()
        .filter(|t| duduclaw_core::tool_effect::EXPLORE_LANE_BUILTIN_TOOLS.contains(&t.as_str()))
        .collect();
    cmd.args(["--tools", &explore_tools.join(",")]);
    cmd.env(duduclaw_core::ENV_LANE, duduclaw_core::LANE_EXPLORE);
    cmd
}

async fn execute_proactive_check(
    home_dir: &Path,
    agent_id: &str,
    proactive_states: &tokio::sync::Mutex<HashMap<String, crate::proactive::ProactiveState>>,
    timing_deferrals: &crate::proactive_timing::DeferralLedger,
    host_run_notice: Option<&HostRunNotice>,
    budget_gate: Option<&BudgetGate>,
) {
    use crate::proactive;

    if autonomy_gate::check(home_dir, agent_id, AutonomyPath::Heartbeat).is_err() {
        return;
    }
    // Validate agent_id format (defense in depth)
    if agent_id.contains("..") || agent_id.contains('/') || agent_id.contains('\\') || agent_id.contains('\0') {
        warn!(agent = agent_id, "Invalid agent_id in proactive check, skipping");
        return;
    }

    let agent_dir = home_dir.join("agents").join(agent_id);

    // Load agent config for proactive settings
    let config_path = agent_dir.join("agent.toml");
    let config_content = match tokio::fs::read_to_string(&config_path).await {
        Ok(c) => c,
        Err(_) => return,
    };
    let agent_config: duduclaw_core::types::AgentConfig = match toml::from_str(&config_content) {
        Ok(c) => c,
        Err(_) => return,
    };

    if !agent_config.proactive.enabled {
        return;
    }

    // Check quiet hours
    if proactive::is_quiet_hour(&agent_config.proactive) {
        debug!(agent = agent_id, "Proactive check skipped: quiet hours");
        return;
    }

    // Load PROACTIVE.md. os_native agents fall back to the built-in OS-care
    // check — requiring a hand-written file made the whole feature silently
    // dead for every dashboard-configured agent (the P4 field report).
    let os_native = agent_config.capabilities.os_native;
    let proactive_md = match proactive::load_proactive_md(&agent_dir) {
        Some(md) => md,
        None if os_native => proactive::DEFAULT_OS_CARE_CHECKS.to_string(),
        None => {
            debug!(
                agent = agent_id,
                "Proactive check skipped: no PROACTIVE.md (and os_native is off)"
            );
            return;
        }
    };

    // ── U1 natural-timing gate (learned rhythm, sessions.db read-only) ──
    //
    // Complements the static config quiet-hours check above with the
    // *learned* per-agent rhythm: historically-dead hours and mid-flow user
    // turns defer the whole check to the next heartbeat tick. Gating BEFORE
    // the LLM spawn also saves the check's token cost while deferred.
    // Nothing is ever dropped: the check re-runs every heartbeat while the
    // deferral is open, and the gate's 6h hard cap forces execution even if
    // the quiet window persists. Kill switch: `[proactive] natural_timing
    // = false` in the global config.toml restores pre-U1 behaviour.
    {
        let channel_filter = if agent_config.proactive.notify_channel.is_empty() {
            None
        } else {
            Some(agent_config.proactive.notify_channel.as_str())
        };
        let key = format!("proactive:{agent_id}");
        if let crate::proactive_timing::SendDecision::Defer { until, reason } =
            crate::proactive_timing::gate_keyed_send(
                home_dir,
                agent_id,
                channel_filter,
                &key,
                timing_deferrals,
                chrono::Utc::now(),
                "proactive-check",
            )
            .await
        {
            info!(
                agent = agent_id,
                until = %until.to_rfc3339(),
                reason = %reason,
                "Proactive check deferred to natural moment"
            );
            return;
        }
    }

    info!(agent = agent_id, "Proactive check: executing");

    // Build prompt and execute via Claude CLI.
    //
    // Previously used `--print --no-input --system-prompt <inline>` without
    // `--mcp-config`. Three problems with that form:
    //   1. `--no-input` was removed in Claude CLI ≥2.1 (causes hard error).
    //   2. No `--mcp-config` means the agent cannot call Notion / Gmail /
    //      duduclaw MCP tools during a proactive check, so any check that
    //      depends on external state silently no-ops.
    //   3. `--max-turns 3` is too tight for checks that chain tool calls.
    //
    // Fix: mirror the channel_reply spawn path — pass system prompt via a
    // temp file (avoids /proc/PID/cmdline leak), attach the agent's
    // `.mcp.json` with `--strict-mcp-config`, and make max_turns config-
    // driven with a sensible default of 8.
    let mut prompt = proactive::build_proactive_prompt(&proactive_md, agent_id);
    // OS observations: today's frontmost app-usage digest (app names already
    // pass the perception sanitizer inside the summariser). DATA, not orders.
    if os_native {
        if let Some(summary) = proactive::frontmost_daily_summary(home_dir, agent_id) {
            prompt.push_str(&format!(
                "\n<os_observations>\n{summary}\n</os_observations>\n"
            ));
        }
    }
    let Some(gate) = budget_gate else {
        warn!(agent = agent_id, "Proactive check refused: employee budget callback unavailable");
        return;
    };
    if let Err(reason) = gate(home_dir.to_path_buf(), agent_dir.clone(), agent_id.to_owned()).await {
        warn!(agent = agent_id, "Proactive check refused: {reason}");
        return;
    }
    let result = if duduclaw_core::execution_gate::isolation_required() {
        let Some(invoker) = PROTECTED_PROACTIVE.get() else {
            warn!(agent = agent_id, "Protected heartbeat invoker unavailable");
            return;
        };
        let material = serde_json::json!({"agent_id": agent_id,
            "proactive": agent_config.proactive, "checks": proactive_md});
        match invoker(home_dir.to_owned(), agent_id.to_owned(), prompt, material).await {
            Ok(result) => result,
            Err(error) => {
                warn!(agent = agent_id, %error, "Protected heartbeat refused");
                return;
            }
        }
    } else { match duduclaw_core::which_claude() {
        Some(claude_path) => {
            // Not the task sandbox: the check needs the agent's MCP tools.
            // Report it for a sandbox-enabled employee (the gateway's notice
            // is once per agent per process; sandbox off ⇒ nothing).
            if let Some(notice) = host_run_notice {
                notice(home_dir, agent_id, agent_config.container.sandbox_enabled);
            }
            // `.mcp.json` platform fix: regenerate the DuDuClaw entry before
            // the CLI starts every server the file lists; refuse the check
            // when the file cannot be confirmed (audited inside).
            {
                let dir_owned = agent_dir.clone();
                match tokio::task::spawn_blocking(move || {
                    crate::mcp_template::prepare_mcp_config_for_spawn(&dir_owned)
                })
                .await
                {
                    Ok(Ok(_)) => {}
                    Ok(Err(msg)) => {
                        warn!(agent = agent_id, "Proactive check skipped: {msg}");
                        return;
                    }
                    Err(e) => {
                        warn!(agent = agent_id, "Proactive check skipped: MCP config check failed: {e}");
                        return;
                    }
                }
            }
            // Write system prompt to a temp file — Claude CLI ≥2 supports
            // --system-prompt-file and this avoids cmdline length / leak issues.
            let prompt_file = match tempfile::NamedTempFile::new() {
                Ok(mut f) => {
                    use std::io::Write;
                    if let Err(e) = f.write_all(prompt.as_bytes()) {
                        warn!(agent = agent_id, "Proactive temp-file write failed: {e}");
                        return;
                    }
                    f
                }
                Err(e) => {
                    warn!(agent = agent_id, "Proactive temp-file create failed: {e}");
                    return;
                }
            };
            let prompt_path = prompt_file.path().to_path_buf();

            let mut cmd = proactive_command(&claude_path, &prompt_path, &agent_dir,
                agent_config.proactive.max_turns, &agent_config.capabilities);

            // Attach agent's MCP server definitions so Notion/Gmail/etc tools
            // are available during the proactive run. `--strict-mcp-config`
            // prevents ambient global MCP from leaking in.
            //
            // Third-party stdio servers are routed through `duduclaw
            // mcp-proxy` (2026-10-08), which applies the explore lane to
            // their tools: only tools classed `read` are listed and callable,
            // third-party annotations never lower the Modify default, so
            // no third-party tools qualify for this read-only lane. Remote
            // bridges gate themselves (they inherit `DUDUCLAW_LANE`). If the
            // rewritten config cannot be written the check is skipped rather
            // than started with ungated servers.
            let mcp_json = agent_dir.join(".mcp.json");
            let mut _gated_mcp: Option<tempfile::TempPath> = None;
            if mcp_json.exists() {
                let mut target = mcp_json.to_string_lossy().to_string();
                match explore_lane_mcp_config(home_dir, agent_id, &mcp_json) {
                    Ok(Some(tmp)) => {
                        target = tmp.to_string_lossy().to_string();
                        _gated_mcp = Some(tmp);
                    }
                    Ok(None) => {}
                    Err(e) => {
                        warn!(agent = agent_id, "Proactive check skipped: {e}");
                        return;
                    }
                }
                cmd.args(["--mcp-config", &target]);
                cmd.arg("--strict-mcp-config");
            }

            // Preparation can await disk and MCP validation; honor a pause
            // that arrived during it before launching the employee.
            let Ok(admission) = autonomy_gate::admit(home_dir, agent_id, AutonomyPath::Heartbeat).await else {
                return;
            };
            cmd.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
            let _run_identity = match duduclaw_core::run_credential::background_lease(
                home_dir, agent_id, "claude", "heartbeat", 300) {
                Ok(guard) => guard,
                Err(_) => {
                    warn!(agent = agent_id, "Proactive check skipped: run identity unavailable");
                    return;
                }
            };
            cmd.env(duduclaw_core::run_credential::ENV_RUN_CREDENTIAL, _run_identity.credential().expose());
            cmd.env_remove(duduclaw_core::run_credential::ENV_IDENTITY_URL);
            cmd.env_remove(duduclaw_core::run_credential::ENV_IDENTITY_ENDPOINT);
            cmd.env(duduclaw_core::run_credential::ENV_IDENTITY_SERVER, _run_identity.identity_server().unwrap_or(""));
            if let Some(url) = _run_identity.identity_endpoint() {
                cmd.env(duduclaw_core::run_credential::ENV_IDENTITY_ENDPOINT, url);
            }
            let child = duduclaw_core::execution_gate::with_runtime(
            duduclaw_core::execution_gate::RuntimeKind::Claude,
            duduclaw_core::execution_gate::spawn_bound(&mut cmd,
                duduclaw_core::execution_gate::ExecutionClass::Heartbeat, Some(_run_identity.spawn_binding()))).await;
            drop(admission);
            let output = match child {
                Ok(child) => match tokio::time::timeout(
                    std::time::Duration::from_secs(300), child.wait_with_output()).await {
                    Ok(output) => output,
                    Err(_) => {
                        warn!(agent = agent_id, "Proactive check timed out");
                        return;
                    }
                },
                Err(error) => Err(error),
            };
            drop(prompt_file); // explicit: temp file survives until after spawn exits
            match output {
                Ok(o) if o.status.success() => {
                    duduclaw_core::run_credential::redact(&String::from_utf8_lossy(&o.stdout)).into_owned()
                }
                Ok(o) => {
                    let stderr_snippet: String = duduclaw_core::run_credential::redact(&String::from_utf8_lossy(&o.stderr)).chars().take(200).collect();
                    warn!(agent = agent_id, stderr = %stderr_snippet, "Proactive Claude failed");
                    return;
                }
                Err(e) => {
                    warn!(agent = agent_id, "Proactive exec error: {e}");
                    return;
                }
            }
        }
        None => {
            warn!(agent = agent_id, "Proactive check: claude CLI not found");
            return;
        }
    }};

    // Parse result — silent or actionable?
    match proactive::parse_proactive_result(&result) {
        None => {
            debug!(agent = agent_id, "Proactive check: PROACTIVE_OK (silent)");
            let mut states = proactive_states.lock().await;
            states
                .entry(agent_id.to_string())
                .or_insert_with(crate::proactive::ProactiveState::new)
                .record_silent();
        }
        Some(message) => {
            // Rate limit check
            {
                let mut states = proactive_states.lock().await;
                let state = states
                    .entry(agent_id.to_string())
                    .or_insert_with(crate::proactive::ProactiveState::new);
                if !state.can_send(agent_config.proactive.max_messages_per_hour) {
                    debug!(agent = agent_id, "Proactive notification skipped: rate limit exceeded");
                    return;
                }
                state.record_sent();
            }

            info!(agent = agent_id, msg_len = message.len(), "Proactive check: notification to send");

            // Route notification to channel via bus_queue. Explicit target
            // wins; empty target falls back to the agent's most recent
            // pushable channel conversation (sessions.db) — an unset field no
            // longer silently discards the whole feature.
            let notify = &agent_config.proactive;
            // B11: a fallback conversation that came in through an employee's
            // own bot / app goes out through the same one.
            let mut sender_agent: Option<String> = None;
            let target = if !notify.notify_channel.is_empty() && !notify.notify_chat_id.is_empty()
            {
                Some((notify.notify_channel.clone(), notify.notify_chat_id.clone()))
            } else {
                let home = home_dir.to_path_buf();
                let aid = agent_id.to_string();
                let fallback = tokio::task::spawn_blocking(move || {
                    proactive::resolve_notify_fallback_with_sender(&home, &aid)
                })
                .await
                .ok()
                .flatten()
                .map(|(ch, chat, sender)| {
                    sender_agent = sender;
                    (ch, chat)
                });
                if let Some((ch, chat)) = &fallback {
                    info!(
                        agent = agent_id,
                        channel = %ch,
                        chat_id = %chat,
                        "Proactive notify target unset — falling back to most recent conversation"
                    );
                }
                fallback
            };
            if let Some((channel, chat_id)) = target {
                // W3-1 (D5): a proactive nudge is unsolicited by definition —
                // the single worst thing to drop into a conversation a human
                // has taken over. Discarded rather than queued: "你已經連續
                // 工作兩小時了" delivered an hour late is not a late reminder,
                // it is a wrong one.
                if duduclaw_core::takeover_state::is_target_paused(home_dir, &channel, &chat_id) {
                    info!(
                        agent = agent_id,
                        %channel,
                        %chat_id,
                        "Proactive notification skipped: a human is handling this conversation"
                    );
                    return;
                }
                let bus_entry = serde_json::json!({
                    "type": "proactive_notification",
                    "agent_id": agent_id,
                    "channel": channel,
                    "chat_id": chat_id,
                    "thread_id": notify.notify_thread_id,
                    "sender_agent": sender_agent,
                    "message": message,
                    "timestamp": chrono::Utc::now().to_rfc3339(),
                });
                let queue_path = home_dir.join("bus_queue.jsonl");
                let line = format!("{}\n", bus_entry);
                match tokio::task::spawn_blocking(move || append_proactive_notification(&queue_path, &line)).await {
                    Ok(Ok(())) => info!(agent = agent_id, %channel, "Proactive notification queued"),
                    Ok(Err(error)) => {
                        warn!(agent = agent_id, %channel, %error, "Failed to queue proactive notification");
                    }
                    Err(error) => {
                        warn!(agent = agent_id, %channel, %error, "Proactive notification queue task failed");
                    }
                }
            } else {
                warn!(
                    agent = agent_id,
                    "Proactive notification dropped: no notify target configured and no \
                     recent channel conversation to fall back to"
                );
            }
        }
    }
}

// ── Helpers ───────────────────────────────────────────────────

fn append_proactive_notification(queue_path: &Path, line: &str) -> std::io::Result<()> {
    use std::io::Write;

    // Open the current data inode only after locking the sidecar shared with
    // the dispatcher, which can atomically replace the queue.
    duduclaw_core::with_file_lock(queue_path, || {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(queue_path)?;
        duduclaw_core::platform::flock_exclusive(&file)?;
        file.write_all(line.as_bytes())
    })
}

/// Parse a cron expression via the shared normaliser (5→6 field promotion
/// plus Unix→Quartz day-of-week translation, same as the cron scheduler).
fn parse_cron(expr: &str) -> Option<Schedule> {
    let trimmed = expr.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalised = duduclaw_core::cron_tz::normalise_cron(trimmed);
    match normalised.parse::<Schedule>() {
        Ok(s) => Some(s),
        Err(e) => {
            warn!(cron = trimmed, "Invalid cron expression: {e}");
            None
        }
    }
}

/// Count pending `agent_message` entries in bus_queue.jsonl for a specific agent.
async fn count_pending_bus_messages(home_dir: &Path, agent_id: &str) -> usize {
    let queue_path = home_dir.join("bus_queue.jsonl");
    let content = match tokio::fs::read_to_string(&queue_path).await {
        Ok(c) => c,
        Err(_) => return 0,
    };
    content
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|v| {
            v.get("type").and_then(|t| t.as_str()) == Some("agent_message")
                && v.get("agent_id").and_then(|a| a.as_str()) == Some(agent_id)
        })
        .count()
}

// ── Public entry point ────────────────────────────────────────

/// Start the unified heartbeat scheduler as a background task.
///
/// Returns the `Arc<HeartbeatScheduler>` so callers can query status
/// or trigger on-demand heartbeats.
pub fn start_heartbeat_scheduler(
    home_dir: PathBuf,
    registry: Arc<RwLock<AgentRegistry>>,
) -> Arc<HeartbeatScheduler> {
    start_heartbeat_scheduler_with(home_dir, registry, None, None, None)
}

/// Same as [`start_heartbeat_scheduler`] but allows the caller to install a
/// channel for [`SilenceBreakerEvent`]s. Used by the gateway to convert
/// silence detection into a real forced-reflection trigger.
pub fn start_heartbeat_scheduler_with(
    home_dir: PathBuf,
    registry: Arc<RwLock<AgentRegistry>>,
    silence_tx: Option<tokio::sync::mpsc::UnboundedSender<SilenceBreakerEvent>>,
    host_run_notice: Option<HostRunNotice>,
    budget_gate: Option<BudgetGate>,
) -> Arc<HeartbeatScheduler> {
    let mut sched = HeartbeatScheduler::new(home_dir, registry);
    if let Some(tx) = silence_tx {
        sched = sched.with_silence_tx(tx);
    }
    if let Some(notice) = host_run_notice {
        sched = sched.with_host_run_notice(notice);
    }
    if let Some(gate) = budget_gate {
        sched = sched.with_budget_gate(gate);
    }
    let scheduler = Arc::new(sched);
    let s = scheduler.clone();
    tokio::spawn(async move {
        s.run().await;
    });
    scheduler
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    const PROACTIVE_QUEUE_ROW: &str = "{\"type\":\"proactive_notification\",\"message\":\"test\"}\n";

    #[test]
    fn proactive_queue_writer_uses_dispatcher_sidecar_before_opening_data_file() {
        use duduclaw_core::fs_lock::{lock_exclusive, with_lock_deadline};
        use std::time::Instant;

        let home = tempfile::tempdir().unwrap();
        let queue_path = home.path().join("bus_queue.jsonl");
        let dispatcher_lock = lock_exclusive(&queue_path).unwrap();
        let error = with_lock_deadline(Instant::now() + Duration::from_millis(100), || {
            append_proactive_notification(&queue_path, PROACTIVE_QUEUE_ROW)
        })
        .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
        assert!(!queue_path.exists(), "writer opened the data file before locking the sidecar");

        drop(dispatcher_lock);
        append_proactive_notification(&queue_path, PROACTIVE_QUEUE_ROW).unwrap();
        assert_eq!(std::fs::read_to_string(&queue_path).unwrap(), PROACTIVE_QUEUE_ROW);
    }

    #[test]
    fn proactive_queue_writer_leaves_data_untouched_if_sidecar_cannot_open() {
        let home = tempfile::tempdir().unwrap();
        let queue_path = home.path().join("bus_queue.jsonl");
        let original = "{\"type\":\"agent_response\",\"message_id\":\"existing\"}\n";
        std::fs::write(&queue_path, original).unwrap();
        std::fs::create_dir(home.path().join("bus_queue.jsonl.lock")).unwrap();

        assert!(append_proactive_notification(&queue_path, PROACTIVE_QUEUE_ROW).is_err());
        assert_eq!(std::fs::read_to_string(&queue_path).unwrap(), original);
    }

    fn make_live_agent(
        cron: &str,
        cron_timezone: &str,
    ) -> LiveAgent {
        LiveAgent {
            agent_id: "test".into(),
            config: HeartbeatConfig {
                enabled: true,
                interval_seconds: 300,
                max_concurrent_runs: 1,
                cron: cron.into(),
                cron_timezone: cron_timezone.into(),
            },
            max_silence_hours: 4.0,
            schedule: parse_cron(cron),
            cron_tz: resolve_cron_tz("test", cron_timezone),
            last_run: None,
            last_evolution_trigger: None,
            total_runs: 0,
            active_runs: Arc::new(tokio::sync::Semaphore::new(1)),
            evolution_enabled: false,
        }
    }

    #[test]
    fn should_fire_respects_cron_timezone() {
        // "0 9 * * *" in Asia/Taipei = 01:00 UTC.
        let agent = make_live_agent("0 9 * * *", "Asia/Taipei");

        // 00:59 UTC (08:59 Taipei) → no fire.
        let before = Utc.with_ymd_and_hms(2026, 4, 22, 0, 59, 0).unwrap();
        assert!(!agent.should_fire(before));

        // 01:00 UTC (09:00 Taipei) → fire.
        let at = Utc.with_ymd_and_hms(2026, 4, 22, 1, 0, 0).unwrap();
        assert!(agent.should_fire(at));
    }

    #[test]
    fn should_fire_utc_fallback_when_tz_empty() {
        // Same cron expression, no timezone → UTC, so 09:00 UTC is the fire time.
        let agent = make_live_agent("0 9 * * *", "");

        // 01:00 UTC → NOT fire (Taipei 09:00, but we're in UTC mode).
        let at_tpe = Utc.with_ymd_and_hms(2026, 4, 22, 1, 0, 0).unwrap();
        assert!(!agent.should_fire(at_tpe));

        // 09:00 UTC → fire.
        let at_utc = Utc.with_ymd_and_hms(2026, 4, 22, 9, 0, 0).unwrap();
        assert!(agent.should_fire(at_utc));
    }

    #[test]
    fn should_fire_invalid_tz_falls_back_to_utc() {
        // Unknown IANA name should resolve to None and behave like UTC.
        let agent = make_live_agent("0 9 * * *", "Mars/Olympus");
        assert!(agent.cron_tz.is_none());

        let at_tpe = Utc.with_ymd_and_hms(2026, 4, 22, 1, 0, 0).unwrap();
        assert!(!agent.should_fire(at_tpe));
        let at_utc = Utc.with_ymd_and_hms(2026, 4, 22, 9, 0, 0).unwrap();
        assert!(agent.should_fire(at_utc));
    }

    #[test]
    fn should_fire_disabled_never_fires() {
        let mut agent = make_live_agent("* * * * *", "UTC");
        agent.config.enabled = false;
        let now = Utc.with_ymd_and_hms(2026, 4, 22, 12, 0, 0).unwrap();
        assert!(!agent.should_fire(now));
    }

    #[test]
    fn next_fire_returns_utc_instant_regardless_of_tz() {
        // "0 9 * * *" Asia/Taipei → next fire instant should be 01:00 UTC
        // on the next day when last_run anchors at 01:05 UTC same day.
        let mut agent = make_live_agent("0 9 * * *", "Asia/Taipei");
        agent.last_run = Some(Utc.with_ymd_and_hms(2026, 4, 22, 1, 5, 0).unwrap());
        let next = agent.next_fire().expect("cron is set so next_fire is Some");
        assert_eq!(next, Utc.with_ymd_and_hms(2026, 4, 23, 1, 0, 0).unwrap());
    }

    // ── SOUL.md integrity drift detection (2026-05-20, #5) ──
    //
    // Heartbeat now calls soul_guard::check_soul_integrity per agent every
    // tick. The tests below cover the three observable outcomes:
    //   1. No SOUL.md → silent skip, no audit row, no warn log
    //   2. SOUL.md matches stored hash → silent debug, no audit row
    //   3. SOUL.md differs from stored hash → WARN log + drift audit row
    // We assert via the audit log because that's the operator-visible artefact.

    fn read_audit_rows(home: &Path, tool: &str) -> Vec<serde_json::Value> {
        let path = home.join("tool_calls.jsonl");
        if !path.exists() {
            return vec![];
        }
        std::fs::read_to_string(&path)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter(|v| v.get("tool_name").and_then(|t| t.as_str()) == Some(tool))
            .collect()
    }

    #[test]
    fn task_principal_read_errors_are_not_employee_owned_work() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE tasks (id TEXT PRIMARY KEY, on_behalf_of TEXT);
            INSERT INTO tasks VALUES ('owned', 'user:person'), ('old', NULL), ('bad', X'FF');").unwrap();
        assert_eq!(task_principal(&db, "owned", true).unwrap().as_deref(), Some("user:person"));
        assert_eq!(task_principal(&db, "old", true).unwrap(), None);
        assert!(task_principal(&db, "bad", true).is_err());
        assert!(task_principal(&db, "missing", true).is_err());
        assert_eq!(task_principal(&db, "legacy", false).unwrap(), None);
    }

    fn make_test_agent_dir(home: &Path, name: &str, soul: Option<&str>) -> std::path::PathBuf {
        let agent_dir = home.join("agents").join(name);
        std::fs::create_dir_all(&agent_dir).unwrap();
        if let Some(soul_content) = soul {
            std::fs::write(agent_dir.join("SOUL.md"), soul_content).unwrap();
        }
        agent_dir
    }

    #[tokio::test]
    async fn soul_integrity_check_skips_agent_without_soul() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        // No SOUL.md.
        make_test_agent_dir(home, "stub", None);

        check_soul_integrity_with_audit(home, "stub").await;

        let rows = read_audit_rows(home, "_soul_integrity_drift");
        assert!(rows.is_empty(), "agent without SOUL.md must not emit a drift audit row");
    }

    #[tokio::test]
    async fn soul_integrity_check_clean_when_hash_matches() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let soul = "## Identity\n\nI am the test agent.\n";
        let agent_dir = make_test_agent_dir(home, "matchy", Some(soul));
        // Bootstrap soul_guard hash to match current content.
        duduclaw_security::soul_guard::accept_soul_change("matchy", &agent_dir).unwrap();

        check_soul_integrity_with_audit(home, "matchy").await;

        let rows = read_audit_rows(home, "_soul_integrity_drift");
        assert!(
            rows.is_empty(),
            "matching hash must not flag drift; rows={:?}",
            rows
        );
    }

    #[tokio::test]
    async fn soul_integrity_check_emits_audit_on_drift() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let agent_dir = make_test_agent_dir(home, "drifty", Some("## v1\n\noriginal content\n"));
        // Bootstrap hash to v1.
        duduclaw_security::soul_guard::accept_soul_change("drifty", &agent_dir).unwrap();

        // Simulate out-of-band tampering: rewrite SOUL.md without updating the hash.
        std::fs::write(
            agent_dir.join("SOUL.md"),
            "## v2\n\nTAMPERED content — written outside MCP\n",
        )
        .unwrap();

        check_soul_integrity_with_audit(home, "drifty").await;

        let rows = read_audit_rows(home, "_soul_integrity_drift");
        assert_eq!(rows.len(), 1, "one drift audit row expected; got: {rows:?}");
        let row = &rows[0];
        assert_eq!(row.get("agent_id").and_then(|v| v.as_str()), Some("drifty"));
        assert_eq!(row.get("success").and_then(|v| v.as_bool()), Some(false));
        let summary = row.get("params_summary").and_then(|v| v.as_str()).unwrap_or("");
        assert!(
            summary.contains("drift:") && summary.contains("current=") && summary.contains("expected="),
            "drift audit summary should include current + expected hash; got: {summary}"
        );
        // The same drifted content is not reported again on the next tick.
        check_soul_integrity_with_audit(home, "drifty").await;
        assert_eq!(read_audit_rows(home, "_soul_integrity_drift").len(), 1);
    }

    #[tokio::test]
    async fn instructions_drift_is_audited_once_per_content() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let agent_dir = make_test_agent_dir(home, "ins", None);
        std::fs::write(agent_dir.join("INSTRUCTIONS.md"), "v1").unwrap();
        // First check establishes the baseline: no row.
        check_profile_integrity_with_audit(home, "ins", duduclaw_security::soul_guard::ProtectedDoc::Instructions).await;
        assert!(read_audit_rows(home, "_instructions_integrity_drift").is_empty());
        std::fs::write(agent_dir.join("INSTRUCTIONS.md"), "edited outside").unwrap();
        check_profile_integrity_with_audit(home, "ins", duduclaw_security::soul_guard::ProtectedDoc::Instructions).await;
        check_profile_integrity_with_audit(home, "ins", duduclaw_security::soul_guard::ProtectedDoc::Instructions).await;
        assert_eq!(read_audit_rows(home, "_instructions_integrity_drift").len(), 1);
        std::fs::write(agent_dir.join("INSTRUCTIONS.md"), "edited again").unwrap();
        check_profile_integrity_with_audit(home, "ins", duduclaw_security::soul_guard::ProtectedDoc::Instructions).await;
        assert_eq!(read_audit_rows(home, "_instructions_integrity_drift").len(), 2);
    }

    // ── WP21 collateral fix: `poll_assigned_tasks` enqueues wake-ups by
    //    writing raw SQL directly to `message_queue`. The v1.53 dispatcher
    //    delegation gate (`delegation_gate.rs`) will flip its "no sender
    //    stamped" branch from ALLOW to DENY, so every row this function
    //    inserts must carry `sender_agent`/`origin_agent = "heartbeat"` (the
    //    `duduclaw_core::SYSTEM_SENDERS` spelling — NOT the `sender` column's
    //    `heartbeat-scheduler`, which stays as-is for existing queries/UI). ──

    /// Minimal `tasks.db` schema covering exactly the columns
    /// `poll_assigned_tasks`'s two queries touch (real schema in
    /// `duduclaw-gateway/src/task_store.rs` has far more; this mirrors just
    /// what's read).
    fn init_test_tasks_db(path: &Path) {
        let agent_dir = path.parent().unwrap().join("agents/worker");
        std::fs::create_dir_all(&agent_dir).unwrap();
        std::fs::write(agent_dir.join("agent.toml"), "[agent]\nname = \"worker\"\nstatus = \"active\"\n").unwrap();
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE tasks (
                 id             TEXT PRIMARY KEY,
                 title          TEXT NOT NULL,
                 status         TEXT NOT NULL,
                 priority       TEXT NOT NULL DEFAULT 'medium',
                 assigned_to    TEXT NOT NULL,
                 goal_mode      INTEGER,
                 source_channel TEXT,
                 source_chat_id TEXT,
                 created_at     TEXT NOT NULL,
                 updated_at     TEXT NOT NULL
             );",
        )
        .unwrap();
    }

    /// Minimal `message_queue.db` schema mirroring the production shape in
    /// `duduclaw-gateway/src/message_queue.rs` (subset — only the columns
    /// `poll_assigned_tasks`'s INSERT and this test's read-back use).
    fn init_test_queue_db(path: &Path) {
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE message_queue (
                 id               TEXT PRIMARY KEY,
                 sender           TEXT NOT NULL,
                 target           TEXT NOT NULL,
                 payload          TEXT NOT NULL,
                 status           TEXT NOT NULL,
                 retry_count      INTEGER NOT NULL DEFAULT 0,
                 delegation_depth INTEGER NOT NULL DEFAULT 0,
                 origin_agent     TEXT,
                 sender_agent     TEXT,
                 created_at       TEXT NOT NULL
             );",
        )
        .unwrap();
    }

    #[tokio::test]
    async fn autonomy_pause_heartbeat_cycle_skips_work_then_resumes() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let agent_dir = make_test_agent_dir(home, "cycle", Some("original"));
        std::fs::write(agent_dir.join("agent.toml"), "[agent]\nname = \"cycle\"\nstatus = \"active\"\n").unwrap();
        duduclaw_security::soul_guard::accept_soul_change("cycle", &agent_dir).unwrap();
        std::fs::write(agent_dir.join("SOUL.md"), "changed").unwrap();
        let semaphore = tokio::sync::Semaphore::new(1);
        let states = tokio::sync::Mutex::new(HashMap::new());
        let timing = crate::proactive_timing::DeferralLedger::new();
        autonomy_gate::set_pause(home, Some("cycle"), "maintenance", "user").unwrap();
        execute_heartbeat(home, "cycle", &semaphore, &states, &timing, None, None).await;
        assert!(read_audit_rows(home, "_soul_integrity_drift").is_empty());
        autonomy_gate::resume(home, Some("cycle")).unwrap();
        execute_heartbeat(home, "cycle", &semaphore, &states, &timing, None, None).await;
        assert_eq!(read_audit_rows(home, "_soul_integrity_drift").len(), 1);
    }

    #[tokio::test]
    async fn autonomy_pause_heartbeat_task_pull_resumes_without_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        init_test_tasks_db(&home.join("tasks.db"));
        init_test_queue_db(&home.join("message_queue.db"));
        let tasks = rusqlite::Connection::open(home.join("tasks.db")).unwrap();
        let now = Utc::now().to_rfc3339();
        tasks.execute("INSERT INTO tasks(id,title,status,assigned_to,goal_mode,created_at,updated_at) VALUES('pause-task','work','todo','worker',0,?1,?1)", [&now]).unwrap();
        let queue = rusqlite::Connection::open(home.join("message_queue.db")).unwrap();
        let count = || queue.query_row("SELECT COUNT(*) FROM message_queue", [], |row| row.get::<_, i64>(0)).unwrap();
        for target in [Some("worker"), None] {
            autonomy_gate::set_pause(home, target, "maintenance", "user").unwrap();
            poll_assigned_tasks(home, "worker").await.unwrap();
            assert_eq!(count(), 0);
            autonomy_gate::resume(home, target).unwrap();
        }
        // Lifecycle Paused has the same effect even without an autonomy entry.
        let config = home.join("agents/worker/agent.toml");
        std::fs::write(&config, "[agent]\nname = \"worker\"\nstatus = \"paused\"\n").unwrap();
        poll_assigned_tasks(home, "worker").await.unwrap();
        assert_eq!(count(), 0);
        std::fs::write(&config, "[agent]\nname = \"worker\"\nstatus = \"active\"\n").unwrap();
        poll_assigned_tasks(home, "worker").await.unwrap();
        assert_eq!(count(), 1);
    }

    #[tokio::test]
    async fn discovery_and_unknown_kinds_never_generate_ordinary_worker_heartbeat() {
        for kind in ["discovery", "unrecognized"] {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path();
            init_test_tasks_db(&home.join("tasks.db"));
            init_test_queue_db(&home.join("message_queue.db"));
            let tasks = rusqlite::Connection::open(home.join("tasks.db")).unwrap();
            tasks.execute("ALTER TABLE tasks ADD COLUMN kind TEXT NOT NULL DEFAULT 'task'", []).unwrap();
            let old = (chrono::Utc::now() - chrono::Duration::hours(2)).to_rfc3339();
            for (id,status) in [("queued", "pending"), ("active", "in_progress")] {
                tasks.execute("INSERT INTO tasks(id,title,status,assigned_to,goal_mode,created_at,updated_at,kind)
                    VALUES(?1,'discovery fixture',?2,'worker',0,?3,?3,?4)",
                    rusqlite::params![id,status,old,kind]).unwrap();
            }
            poll_assigned_tasks(home,"worker").await.unwrap();
            let queue=rusqlite::Connection::open(home.join("message_queue.db")).unwrap();
            let count:i64=queue.query_row("SELECT COUNT(*) FROM message_queue",[],|row|row.get(0)).unwrap();
            assert_eq!(count,0,"{kind} must not wake an ordinary worker through pending or stall SQL");
        }
    }

    #[tokio::test]
    async fn poll_assigned_tasks_stamps_heartbeat_sender_for_todo_wakeup() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();

        let tasks_path = home.join("tasks.db");
        let queue_path = home.join("message_queue.db");
        init_test_tasks_db(&tasks_path);
        init_test_queue_db(&queue_path);

        let now = chrono::Utc::now().to_rfc3339();
        {
            let conn = rusqlite::Connection::open(&tasks_path).unwrap();
            conn.execute(
                "INSERT INTO tasks (id, title, status, priority, assigned_to, goal_mode, created_at, updated_at) \
                 VALUES ('t1', '待辦任務', 'todo', 'high', 'worker', 0, ?1, ?1)",
                rusqlite::params![&now],
            )
            .unwrap();
        }

        poll_assigned_tasks(home, "worker").await.unwrap();

        let conn = rusqlite::Connection::open(&queue_path).unwrap();
        let (sender, sender_agent, origin_agent): (String, Option<String>, Option<String>) = conn
            .query_row(
                "SELECT sender, sender_agent, origin_agent FROM message_queue WHERE target = 'worker'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();

        assert_eq!(sender, "heartbeat-scheduler", "sender column stays unchanged");
        assert_eq!(
            sender_agent.as_deref(),
            Some("heartbeat"),
            "sender_agent must be stamped with the SYSTEM_SENDERS spelling"
        );
        assert_eq!(
            origin_agent.as_deref(),
            Some("heartbeat"),
            "origin_agent must be stamped with the SYSTEM_SENDERS spelling"
        );
    }

    #[tokio::test]
    async fn poll_assigned_tasks_stamps_heartbeat_sender_for_stall_wakeup() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();

        let tasks_path = home.join("tasks.db");
        let queue_path = home.join("message_queue.db");
        init_test_tasks_db(&tasks_path);
        init_test_queue_db(&queue_path);

        // updated_at 40 minutes ago — past the 30-minute stall cutoff.
        let stale = (chrono::Utc::now() - chrono::Duration::minutes(40)).to_rfc3339();
        {
            let conn = rusqlite::Connection::open(&tasks_path).unwrap();
            conn.execute(
                "INSERT INTO tasks (id, title, status, priority, assigned_to, goal_mode, created_at, updated_at) \
                 VALUES ('t2', '停滯任務', 'in_progress', 'medium', 'worker', 0, ?1, ?1)",
                rusqlite::params![&stale],
            )
            .unwrap();
        }

        poll_assigned_tasks(home, "worker").await.unwrap();

        let conn = rusqlite::Connection::open(&queue_path).unwrap();
        let (sender_agent, origin_agent): (Option<String>, Option<String>) = conn
            .query_row(
                "SELECT sender_agent, origin_agent FROM message_queue WHERE target = 'worker'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();

        assert_eq!(sender_agent.as_deref(), Some("heartbeat"));
        assert_eq!(origin_agent.as_deref(), Some("heartbeat"));
    }

    // ── W3-1 (D5): the task-board pull is one of the dispatch points a
    //    human takeover must silence. Without this, a manager who takes over
    //    a conversation still gets the agent woken up an hour later and
    //    answering into the same chat. ──

    fn begin_takeover_for(home: &Path, channel: &str, chat_id: &str) {
        duduclaw_core::takeover_state::begin(
            home,
            &duduclaw_core::takeover_state::BeginRequest {
                conversation: format!("{channel}:{chat_id}"),
                agent_id: "worker".into(),
                holder_user_id: "555".into(),
                holder_display: "王小明".into(),
            },
            &duduclaw_core::takeover_state::TakeoverConfig::default(),
            chrono::Utc::now(),
        )
        .unwrap();
    }

    fn queued_count(queue_path: &Path) -> i64 {
        rusqlite::Connection::open(queue_path)
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM message_queue WHERE target = 'worker'",
                [],
                |row| row.get(0),
            )
            .unwrap()
    }

    #[tokio::test]
    async fn poll_assigned_tasks_skips_a_taken_over_conversation() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let tasks_path = home.join("tasks.db");
        let queue_path = home.join("message_queue.db");
        init_test_tasks_db(&tasks_path);
        init_test_queue_db(&queue_path);

        let now = chrono::Utc::now().to_rfc3339();
        {
            let conn = rusqlite::Connection::open(&tasks_path).unwrap();
            conn.execute(
                "INSERT INTO tasks (id, title, status, priority, assigned_to, goal_mode, \
                 source_channel, source_chat_id, created_at, updated_at) \
                 VALUES ('t1', '待辦任務', 'todo', 'high', 'worker', 0, 'telegram', '1', ?1, ?1)",
                rusqlite::params![&now],
            )
            .unwrap();
        }

        begin_takeover_for(home, "telegram", "1");
        poll_assigned_tasks(home, "worker").await.unwrap();
        assert_eq!(
            queued_count(&queue_path),
            0,
            "no wake-up may be queued for a conversation a human is handling"
        );

        // Handing back resumes the pull unchanged.
        duduclaw_core::takeover_state::end(home, "telegram:1", chrono::Utc::now()).unwrap();
        poll_assigned_tasks(home, "worker").await.unwrap();
        assert_eq!(queued_count(&queue_path), 1, "the task is nudged after handback");
    }

    #[tokio::test]
    async fn poll_assigned_tasks_takeover_is_scoped_to_the_matching_conversation() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let tasks_path = home.join("tasks.db");
        let queue_path = home.join("message_queue.db");
        init_test_tasks_db(&tasks_path);
        init_test_queue_db(&queue_path);

        let now = chrono::Utc::now().to_rfc3339();
        {
            let conn = rusqlite::Connection::open(&tasks_path).unwrap();
            conn.execute(
                "INSERT INTO tasks (id, title, status, priority, assigned_to, goal_mode, \
                 source_channel, source_chat_id, created_at, updated_at) \
                 VALUES ('t1', '別的對話', 'todo', 'high', 'worker', 0, 'telegram', '2', ?1, ?1)",
                rusqlite::params![&now],
            )
            .unwrap();
        }

        begin_takeover_for(home, "telegram", "1");
        poll_assigned_tasks(home, "worker").await.unwrap();
        assert_eq!(
            queued_count(&queue_path),
            1,
            "a takeover on one conversation must not mute the whole agent"
        );
    }

    #[tokio::test]
    async fn poll_assigned_tasks_without_a_source_conversation_is_unaffected() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let tasks_path = home.join("tasks.db");
        let queue_path = home.join("message_queue.db");
        init_test_tasks_db(&tasks_path);
        init_test_queue_db(&queue_path);

        let now = chrono::Utc::now().to_rfc3339();
        {
            let conn = rusqlite::Connection::open(&tasks_path).unwrap();
            conn.execute(
                "INSERT INTO tasks (id, title, status, priority, assigned_to, goal_mode, created_at, updated_at) \
                 VALUES ('t1', '無來源對話', 'todo', 'high', 'worker', 0, ?1, ?1)",
                rusqlite::params![&now],
            )
            .unwrap();
        }

        begin_takeover_for(home, "telegram", "1");
        poll_assigned_tasks(home, "worker").await.unwrap();
        assert_eq!(queued_count(&queue_path), 1);
    }
}

/// Whether `task_stop_requests` exists (`Some(false)` before the P2-A schema
/// was ever created); `None` when that cannot be read.
fn stop_table_present(tdb: &rusqlite::Connection) -> Option<bool> {
    tdb.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='task_stop_requests')",
        [],
        |r| r.get::<_, bool>(0),
    )
    .ok()
}

/// P2-A M3-5: CTE naming the candidate rows (`candidate_filter`, the same
/// `WHERE` as the main query) whose own id or any ancestor (64 levels, as the
/// gateway's stop check) is the root of a stop request. The walk starts from
/// this employee's candidates only, so its cost is bounded by their number.
fn stop_exclusion_cte(has_stops: bool, candidate_filter: &str) -> String {
    if !has_stops {
        return String::new();
    }
    format!(
        "WITH RECURSIVE hb_anc(cid, id, depth) AS ( \
           SELECT id, id, 0 FROM tasks WHERE {candidate_filter} \
           UNION ALL SELECT hb_anc.cid, t.parent_task_id, hb_anc.depth + 1 FROM tasks t \
             JOIN hb_anc ON t.id = hb_anc.id \
            WHERE t.parent_task_id IS NOT NULL AND hb_anc.depth < 64), \
         hb_stopped(cid) AS (SELECT DISTINCT cid FROM hb_anc \
            WHERE id IN (SELECT root_task_id FROM task_stop_requests))"
    )
}

fn stop_exclusion_filter(has_stops: bool) -> &'static str {
    if has_stops {
        "AND id NOT IN (SELECT cid FROM hb_stopped)"
    } else {
        ""
    }
}

/// The task-board pull's pick: this employee's highest-priority unstarted
/// ordinary task, with stopped-tree members excluded in the query (M3-5).
fn todo_query(has_stops: bool, kind_gate: &str) -> String {
    let todo_filter = format!(
        "assigned_to = ?1 AND status IN ('todo', 'pending') AND COALESCE(goal_mode, 0) = 0 {kind_gate}"
    );
    format!(
        "{} SELECT id, title, priority, source_channel, source_chat_id FROM tasks
          WHERE {todo_filter} {}
          ORDER BY CASE priority
              WHEN 'critical' THEN 0
              WHEN 'urgent'   THEN 1
              WHEN 'high'     THEN 2
              WHEN 'medium'   THEN 3
              ELSE 4
            END, created_at ASC
          LIMIT 1",
        stop_exclusion_cte(has_stops, &todo_filter),
        stop_exclusion_filter(has_stops)
    )
}

/// Whether `task_id` lies in a stopped tree, by the same rule the queries
/// above apply (tests). Unreadable => treated as stopped.
#[cfg(test)]
fn in_stopped_tree(tdb: &rusqlite::Connection, task_id: &str) -> bool {
    let Some(has) = stop_table_present(tdb) else {
        return true;
    };
    if !has {
        return false;
    }
    tdb.query_row(
        &format!(
            "{} SELECT EXISTS(SELECT 1 FROM hb_stopped)",
            stop_exclusion_cte(true, "id = ?1")
        ),
        rusqlite::params![task_id],
        |r| r.get::<_, bool>(0),
    )
    .unwrap_or(true)
}

#[cfg(test)]
mod stop_tree_tests {
    use super::{in_stopped_tree, todo_query};

    fn db(with_stop_table: bool) -> rusqlite::Connection {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE tasks (id TEXT PRIMARY KEY, parent_task_id TEXT);")
            .unwrap();
        if with_stop_table {
            c.execute_batch("CREATE TABLE task_stop_requests (root_task_id TEXT PRIMARY KEY);")
                .unwrap();
        }
        c
    }

    /// Round 4 (M-2): the task-board wake-up skips a task whose ancestor (or
    /// itself) was stopped by an operator, so a stopped tree is not woken.
    #[test]
    fn a_task_under_a_stopped_root_is_skipped() {
        let c = db(true);
        c.execute_batch(
            "INSERT INTO tasks VALUES ('root', NULL), ('child', 'root'), ('grand', 'child'), ('other', NULL);
             INSERT INTO task_stop_requests VALUES ('root');",
        )
        .unwrap();
        assert!(in_stopped_tree(&c, "root"));
        assert!(in_stopped_tree(&c, "child"));
        assert!(in_stopped_tree(&c, "grand"));
        assert!(!in_stopped_tree(&c, "other"));
    }

    /// Before the responsibilities schema exists nothing has been stopped.
    #[test]
    fn no_stop_table_means_nothing_is_stopped() {
        let c = db(false);
        c.execute_batch("INSERT INTO tasks VALUES ('t', NULL);").unwrap();
        assert!(!in_stopped_tree(&c, "t"));
    }

    /// A store that cannot be queried counts as stopped (fail closed).
    #[test]
    fn an_unreadable_store_counts_as_stopped() {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        // The stop table exists but `tasks` does not: the ancestry query fails.
        c.execute_batch("CREATE TABLE task_stop_requests (root_task_id TEXT PRIMARY KEY);")
            .unwrap();
        assert!(in_stopped_tree(&c, "t"));
    }

    /// M3-5: a stopped member at the top of the ordering does not hide the
    /// employee's other work; the pick skips it in the query.
    #[test]
    fn the_pick_skips_stopped_members_and_finds_other_work() {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE tasks (id TEXT PRIMARY KEY, title TEXT, priority TEXT,
                source_channel TEXT, source_chat_id TEXT, assigned_to TEXT, status TEXT,
                goal_mode INTEGER, created_at TEXT, parent_task_id TEXT, kind TEXT);
             CREATE TABLE task_stop_requests (root_task_id TEXT PRIMARY KEY);
             INSERT INTO tasks VALUES
               ('root', 'r', 'medium', NULL, NULL, 'other', 'cancelled', 0, '1', NULL, 'task'),
               ('left', 'l', 'critical', NULL, NULL, 'bob', 'todo', 0, '2', 'root', 'task'),
               ('mine', 'm', 'low', NULL, NULL, 'bob', 'todo', 0, '3', NULL, 'task');
             INSERT INTO task_stop_requests VALUES ('root');",
        )
        .unwrap();
        let pick = |has_stops: bool| -> String {
            c.query_row(
                &todo_query(has_stops, "AND kind IN ('task','goal')"),
                rusqlite::params!["bob"],
                |r| r.get::<_, String>(0),
            )
            .unwrap()
        };
        assert_eq!(pick(true), "mine");
        // Without the stop table the old ordering applies.
        assert_eq!(pick(false), "left");
    }

    /// P2-A L4-1: repeated task-board failures reach the Activity Feed once.
    #[test]
    fn repeated_task_board_failures_are_reported_once() {
        let dir = tempfile::tempdir().unwrap();
        let c = rusqlite::Connection::open(dir.path().join("tasks.db")).unwrap();
        c.execute_batch(
            "CREATE TABLE activity (id TEXT PRIMARY KEY, event_type TEXT NOT NULL,
                agent_id TEXT NOT NULL, task_id TEXT, summary TEXT NOT NULL,
                timestamp TEXT NOT NULL, metadata TEXT);",
        )
        .unwrap();
        let rows = || -> i64 {
            c.query_row(
                "SELECT COUNT(*) FROM activity WHERE event_type = 'heartbeat.task_board_unavailable'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        };
        let err: Result<(), String> = Err("query todo: disk I/O error".into());
        super::note_task_board_poll(dir.path(), "bob", &err);
        super::note_task_board_poll(dir.path(), "bob", &err);
        assert_eq!(rows(), 0, "below the threshold");
        super::note_task_board_poll(dir.path(), "bob", &err);
        assert_eq!(rows(), 1);
        super::note_task_board_poll(dir.path(), "bob", &Ok(()));
        for _ in 0..5 {
            super::note_task_board_poll(dir.path(), "bob", &err);
        }
        assert_eq!(rows(), 1, "once per process per employee");
    }
}

/// The explore-lane `--mcp-config` for a proactive check: third-party stdio
/// servers wrapped in `duduclaw mcp-proxy` (tool gate only). `Ok(None)` ⇒
/// nothing to wrap, use the file as is.
fn explore_lane_mcp_config(
    home_dir: &std::path::Path,
    agent_id: &str,
    mcp_json: &std::path::Path,
) -> Result<Option<tempfile::TempPath>, String> {
    use duduclaw_core::mcp_proxy_rewrite::{ProxyPurpose, rewrite_mcp_config_for_gate};
    let raw = std::fs::read_to_string(mcp_json).map_err(|e| format!("cannot read .mcp.json: {e}"))?;
    let parsed: serde_json::Value =
        serde_json::from_str(&raw).map_err(|e| format!("malformed .mcp.json: {e}"))?;
    let exe = duduclaw_core::resolve_duduclaw_bin();
    let own = duduclaw_core::mcp_proxy_rewrite::canonical_duduclaw_server(home_dir, agent_id, &exe);
    duduclaw_core::mcp_proxy_rewrite::validate_raw_mcp_config(&parsed, &exe, &own)
        .map_err(|e| crate::mcp_spawn_gate::spawn_gate_error(&e))?;
    let rewrite = rewrite_mcp_config_for_gate(
        &parsed,
        &exe,
        ProxyPurpose { redaction: false, tool_gate: true, secret_env: true },
        &own,
    ).map_err(|e| crate::mcp_spawn_gate::spawn_gate_error(&e))?;
    // Direct `url` / `type` entries cannot be gated; they were removed.
    for server in &rewrite.dropped_remote {
        duduclaw_security::audit::append_audit_event(
            home_dir,
            &duduclaw_security::audit::AuditEvent::new(
                "third_party_remote_entry_dropped",
                agent_id,
                duduclaw_security::audit::Severity::Warning,
                serde_json::json!({
                    "server": server,
                    "explore_lane": true,
                    "path": "heartbeat_proactive",
                    "fix": "connect it with mcp.remote_connect so it runs through the bridge",
                }),
            ),
        );
    }
    let mut rewritten = rewrite.config;
    if duduclaw_core::mcp_proxy_rewrite::has_unrouted_mcp_secret_refs(&rewritten) {
        return Err(crate::mcp_spawn_gate::spawn_gate_error(
            "第三方 MCP 憑證引用無法交由代理解析，已拒絕啟動。",
        ));
    }
    if rewritten == parsed {
        return Ok(None);
    }
    // RM-160: same per-spawn proxy identity as the gateway's Claude spawns
    // (`redaction_proxy::maybe_proxy_mcp_config*`); only this owner-only temp
    // copy carries it. No token source ⇒ nothing attached, as before.
    duduclaw_core::mcp_proxy_rewrite::attach_proxy_identity(&mut rewritten, &exe, &own);
    let mut file = tempfile::Builder::new()
        .prefix("duduclaw-mcp-")
        .suffix(".json")
        .tempfile()
        .map_err(|e| format!("cannot create the gated MCP config: {e}"))?;
    {
        use std::io::Write;
        let body = serde_json::to_string_pretty(&rewritten).map_err(|e| e.to_string())?;
        file.write_all(body.as_bytes()).map_err(|e| format!("cannot write the gated MCP config: {e}"))?;
        file.flush().map_err(|e| e.to_string())?;
    }
    let path = file.into_temp_path();
    duduclaw_core::platform::set_owner_only(&path).ok();
    Ok(Some(path))
}

#[cfg(test)]
mod secret_proxy_gate_tests {
    #[test]
    fn pl0_proactive_spawn_refuses_direct_remote_and_proxies_stdio() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join(".mcp.json");
        let raw = serde_json::json!({"mcpServers": {
            "remote": {"url":"https://example.invalid/mcp"},
            "stdio": {"command":"test-upstream"}
        }}).to_string();
        std::fs::write(&path, &raw).unwrap();
        let guard = super::explore_lane_mcp_config(home.path(), "alice", &path).unwrap().unwrap();
        let effective: serde_json::Value = serde_json::from_slice(&std::fs::read(&guard).unwrap()).unwrap();
        assert!(effective["mcpServers"].get("remote").is_none());
        assert_eq!(effective["mcpServers"]["stdio"]["args"][0], "mcp-proxy");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
        let audit = std::fs::read_to_string(home.path().join("security_audit.jsonl")).unwrap();
        assert!(audit.contains("mcp.remote_connect"));
        assert!(!audit.contains("example.invalid"));
    }

    #[test]
    fn rm160_proactive_proxy_gets_the_spawn_identity_only_in_the_temp_copy() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join(".mcp.json");
        let raw = serde_json::json!({"mcpServers": {"stdio": {"command":"test-upstream"}}}).to_string();
        std::fs::write(&path, &raw).unwrap();
        // No identity.key: no token source, the entry is exactly as before.
        let guard = super::explore_lane_mcp_config(home.path(), "alice", &path).unwrap().unwrap();
        let effective: serde_json::Value = serde_json::from_slice(&std::fs::read(&guard).unwrap()).unwrap();
        assert!(effective["mcpServers"]["stdio"]["env"].get(duduclaw_core::ENV_AGENT_TOKEN).is_none());
        drop(guard);

        duduclaw_core::identity_token::ensure_key(home.path()).unwrap();
        let guard = super::explore_lane_mcp_config(home.path(), "alice", &path).unwrap().unwrap();
        let effective: serde_json::Value = serde_json::from_slice(&std::fs::read(&guard).unwrap()).unwrap();
        let env = &effective["mcpServers"]["stdio"]["env"];
        assert_eq!(effective["mcpServers"]["stdio"]["args"][0], "mcp-proxy");
        assert_eq!(duduclaw_core::identity_token::verify_claim(home.path(), "alice",
            env[duduclaw_core::ENV_AGENT_TOKEN].as_str().unwrap(), true),
            duduclaw_core::IdentityVerdict::Verified);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&guard).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), raw, "the employee's file is never written");
    }

    #[test]
    fn unrouteable_secret_references_refuse_proactive_spawn() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join(".mcp.json");
        let exe = std::env::current_exe().unwrap();
        let defs = [
            serde_json::json!({"env":{"API_KEY":"secret://mcp/vendor/API_KEY"}}),
            serde_json::json!({"command":exe, "args":["mcp-proxy","--server","vendor","--","vendor-mcp"],
                "env":{"API_KEY":"secret://mcp/vendor/API_KEY"}}),
        ];
        for def in defs {
            let raw = serde_json::json!({"mcpServers":{"vendor":def}}).to_string();
            std::fs::write(&path, &raw).unwrap();
            let error = super::explore_lane_mcp_config(home.path(), "alice", &path).unwrap_err();
            assert!(crate::mcp_spawn_gate::is_spawn_gate_error(&error));
            assert!(!error.contains("secret://"));
            assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
        }
    }
}

#[cfg(test)]
mod budget_gate_tests {
    use super::*;

    #[tokio::test]
    async fn budget_refusal_stops_proactive_check_before_host_spawn() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("agents/evaluator");
        std::fs::create_dir_all(&dir).unwrap();
        let mut config: duduclaw_core::types::AgentConfig = toml::from_str(
            include_str!("../../../templates/evaluator/agent.toml"),
        ).unwrap();
        config.proactive.enabled = true;
        config.proactive.quiet_hours_start = 0;
        config.proactive.quiet_hours_end = 0;
        std::fs::write(dir.join("agent.toml"), toml::to_string(&config).unwrap()).unwrap();
        std::fs::write(dir.join("PROACTIVE.md"), "Never execute").unwrap();
        std::fs::write(home.path().join("config.toml"), "[proactive]\nnatural_timing = false\n").unwrap();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = calls.clone();
        let gate: BudgetGate = Arc::new(move |_, _, agent| {
            assert_eq!(agent, "evaluator");
            count.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Err("budget refused".into()) })
        });
        let notice: HostRunNotice = Arc::new(|_, _, _| panic!("must not reach host spawn"));
        execute_proactive_check(home.path(), "evaluator", &tokio::sync::Mutex::new(HashMap::new()),
            &crate::proactive_timing::DeferralLedger::new(), Some(&notice), None).await;
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        execute_proactive_check(home.path(), "evaluator", &tokio::sync::Mutex::new(HashMap::new()),
            &crate::proactive_timing::DeferralLedger::new(), Some(&notice), Some(&gate)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}

#[cfg(test)]
mod execution_backend_equivalence_tests {
    use super::*;
    #[tokio::test]
    async fn heartbeat_backend_command_matches_legacy_argv_env_cwd() {
        let capabilities = duduclaw_core::types::CapabilitiesConfig::default();
        let command = proactive_command("claude", std::path::Path::new("prompt file"), std::path::Path::new("agent cwd"), 8, &capabilities);
        let mut legacy = duduclaw_core::platform::async_command_for("claude");
        duduclaw_core::ns_guard::guard_command(&mut legacy);
        legacy.arg("--print").args(["--system-prompt-file", "prompt file"])
            .args(["--max-turns", "8"]).args(["-p", "Execute the proactive checks now."])
            .current_dir("agent cwd");
        let tools: Vec<String> = capabilities.minimal_builtin_tools(duduclaw_core::tool_effect::EXPLORE_LANE_BUILTIN_TOOLS)
            .into_iter().filter(|tool| duduclaw_core::tool_effect::EXPLORE_LANE_BUILTIN_TOOLS.contains(&tool.as_str())).collect();
        legacy.args(["--tools", &tools.join(",")]);
        legacy.env(duduclaw_core::ENV_LANE, duduclaw_core::LANE_EXPLORE);
        assert_eq!(command.as_std().get_program(), legacy.as_std().get_program());
        assert_eq!(command.as_std().get_args().collect::<Vec<_>>(), legacy.as_std().get_args().collect::<Vec<_>>());
        assert_eq!(command.as_std().get_envs().collect::<Vec<_>>(), legacy.as_std().get_envs().collect::<Vec<_>>());
        assert_eq!(command.as_std().get_current_dir(), legacy.as_std().get_current_dir());
        assert_eq!(duduclaw_core::execution_gate::local_command_roundtrip(command).await.unwrap(),
            duduclaw_core::execution_gate::command_snapshot(&legacy));
    }
}

/// Host-rendered task wake-up; shared with gateway provenance validation.
pub fn task_pull_prompt(task_id: &str, title: &str, priority: &str) -> String {
    let marker = format!("[heartbeat-pull task_id={task_id}]");
    format!(
                    "{marker} 任務看板有一筆指派給你的待辦任務尚未開始：\n\
                     • Task ID: {task_id}\n\
                     • 標題: {title}\n\
                     • 優先級: {priority}\n\n\
                     請使用 MCP 工具 `tasks_claim` 接手這項任務並開始執行；\
                     若無法立即處理，使用 `tasks_block` 並說明阻塞原因。\n\
                     接手後若任務需要較長時間，請每隔幾分鐘呼叫 `tasks_renew` 續約，\
                     否則租約到期任務會被回收並重新派工。"
                )
}

/// Host-rendered task wake-up; shared with gateway provenance validation.
pub fn task_stall_prompt(task_id: &str, title: &str) -> String {
    let marker = format!("[heartbeat-stall task_id={task_id}]");
    format!(
                    "{marker} 你 claim 的任務已停滯超過 30 分鐘無進度：\n\
                     • Task ID: {task_id}\n\
                     • 標題: {title}\n\n\
                     請使用 MCP 工具 `activity_post` 回報目前進度，或在受阻時 \
                     `tasks_block` 標記並說明原因；若仍在處理中，記得呼叫 \
                     `tasks_renew` 續約以免任務被回收。"
                )
}
