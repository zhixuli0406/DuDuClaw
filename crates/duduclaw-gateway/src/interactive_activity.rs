//! Interactive human conversation activity gate for RM-256.
//!
//! Tracks active genuine human conversation turns per gateway home directory
//! using lock-free atomics and an RAII drop guard (`InteractiveTurnGuard`).
//! Mounted exclusively on the 12 verified human interactive entry points
//! (WebChat + messaging channels). Explicitly excluded from `RequestType::Chat`
//! telemetry, `owner_ask` resume, Google authorization resume, and any task
//! executing inside [`crate::autonomous_runtime::is_autonomous_context`].

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};

use chrono::Utc;
use tokio::sync::Notify;

tokio::task_local! {
    static IN_HUMAN_TURN: ();
}

/// Per-home tracker of active interactive human turns and post-turn cooldown.
pub struct InteractiveActivityGate {
    active_turns: AtomicUsize,
    last_idle_unix_ms: AtomicI64,
    notify: Notify,
}

impl Default for InteractiveActivityGate {
    fn default() -> Self {
        Self::new()
    }
}

impl InteractiveActivityGate {
    pub fn new() -> Self {
        Self {
            active_turns: AtomicUsize::new(0),
            last_idle_unix_ms: AtomicI64::new(0),
            notify: Notify::new(),
        }
    }

    /// Increment the active human turn count and return an RAII guard that
    /// decrements on drop (including early return, cancellation, or panic).
    pub fn enter(self: &Arc<Self>) -> InteractiveTurnGuard {
        self.active_turns.fetch_add(1, Ordering::AcqRel);
        InteractiveTurnGuard {
            gate: Arc::clone(self),
        }
    }

    /// Number of currently active interactive human turns.
    pub fn active_turns(&self) -> usize {
        self.active_turns.load(Ordering::Acquire)
    }

    /// True when at least one human turn is active OR the post-turn cooldown
    /// window has not yet elapsed.
    pub fn is_busy(&self, cooldown_secs: u64) -> bool {
        self.is_busy_at(Utc::now().timestamp_millis(), cooldown_secs)
    }

    /// Deterministic timestamp variant of [`Self::is_busy`].
    pub fn is_busy_at(&self, now_unix_ms: i64, cooldown_secs: u64) -> bool {
        if self.active_turns.load(Ordering::Acquire) > 0 {
            return true;
        }
        if cooldown_secs == 0 {
            return false;
        }
        let last_idle = self.last_idle_unix_ms.load(Ordering::Acquire);
        if last_idle <= 0 {
            return false;
        }
        let cooldown_ms = i64::try_from(cooldown_secs)
            .unwrap_or(i64::MAX)
            .saturating_mul(1000);
        now_unix_ms.saturating_sub(last_idle) < cooldown_ms
    }

    /// Remaining cooldown milliseconds once `active_turns == 0`.
    /// Returns `None` while at least one human turn is still active.
    pub fn cooldown_remaining_ms(&self, now_unix_ms: i64, cooldown_secs: u64) -> Option<u64> {
        if self.active_turns.load(Ordering::Acquire) > 0 {
            return None;
        }
        if cooldown_secs == 0 {
            return Some(0);
        }
        let last_idle = self.last_idle_unix_ms.load(Ordering::Acquire);
        if last_idle <= 0 {
            return Some(0);
        }
        let cooldown_ms = i64::try_from(cooldown_secs)
            .unwrap_or(i64::MAX)
            .saturating_mul(1000);
        let end_ms = last_idle.saturating_add(cooldown_ms);
        if now_unix_ms < end_ms {
            Some((end_ms - now_unix_ms) as u64)
        } else {
            Some(0)
        }
    }

    /// Future resolved whenever `active_turns` transitions `1 -> 0`.
    /// Callers MUST pin and call `notified.as_mut().enable()` BEFORE checking
    /// [`Self::is_busy`] to guarantee zero lost wakeups.
    pub fn notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.notify.notified()
    }
}

/// RAII drop guard ensuring `active_turns` is always decremented on exit,
/// cancellation, or panic.
pub struct InteractiveTurnGuard {
    gate: Arc<InteractiveActivityGate>,
}

impl Drop for InteractiveTurnGuard {
    fn drop(&mut self) {
        // Store the idle timestamp before decrementing active_turns so a
        // concurrent reader observing active_turns == 0 always sees a fresh
        // cooldown anchor instead of a stale/zero value.
        self.gate
            .last_idle_unix_ms
            .store(Utc::now().timestamp_millis(), Ordering::Release);
        let prev = self.gate.active_turns.fetch_sub(1, Ordering::AcqRel);
        if prev == 1 {
            self.gate
                .last_idle_unix_ms
                .store(Utc::now().timestamp_millis(), Ordering::Release);
            self.gate.notify.notify_waiters();
        }
    }
}

fn gate_registry() -> &'static StdMutex<HashMap<PathBuf, Arc<InteractiveActivityGate>>> {
    static GATES: OnceLock<StdMutex<HashMap<PathBuf, Arc<InteractiveActivityGate>>>> =
        OnceLock::new();
    GATES.get_or_init(|| StdMutex::new(HashMap::new()))
}

fn canonical_key(home: &Path) -> PathBuf {
    std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf())
}

/// Look up (or create) the process-wide [`InteractiveActivityGate`] for `home`.
pub(crate) fn gate_for_home(home: &Path) -> Arc<InteractiveActivityGate> {
    let key = canonical_key(home);
    let mut map = gate_registry().lock().unwrap_or_else(|e| e.into_inner());
    Arc::clone(
        map.entry(key)
            .or_insert_with(|| Arc::new(InteractiveActivityGate::new())),
    )
}

/// Scope a genuine interactive human conversation turn on `home`.
///
/// - Nested calls inside the same task are deduplicated via `IN_HUMAN_TURN` so
///   one turn increments `active_turns` at most once.
/// - Calls inside [`crate::autonomous_runtime::is_autonomous_context`] are
///   no-ops so background cron/goal/resume work never blocks cron dispatch.
pub(crate) fn human_turn_scope<'a, F: Future + 'a>(
    home: &'a Path,
    future: F,
) -> impl Future<Output = F::Output> + 'a {
    let gate = gate_for_home(home);
    async move {
        if crate::autonomous_runtime::is_autonomous_context()
            || IN_HUMAN_TURN.try_with(|_| ()).is_ok()
        {
            return future.await;
        }
        let _guard = gate.enter();
        IN_HUMAN_TURN.scope((), future).await
    }
}

/// Conditional variant of [`human_turn_scope`]. Only counts as an interactive
/// human turn when `is_human` is true (e.g. excluding bots on Telegram and
/// anonymous public guests on Odoo LiveChat).
pub(crate) fn human_turn_scope_if<'a, F: Future + 'a>(
    home: &'a Path,
    is_human: bool,
    future: F,
) -> impl Future<Output = F::Output> + 'a {
    async move {
        if is_human {
            human_turn_scope(home, future).await
        } else {
            future.await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn raii_guard_tracks_active_turns_and_cleans_up_on_drop_cancel_and_panic() {
        let home = tempfile::tempdir().unwrap();
        let gate = gate_for_home(home.path());
        assert_eq!(gate.active_turns(), 0);
        assert!(!gate.is_busy(5));

        // Basic enter/drop + cooldown.
        {
            let _g1 = gate.enter();
            assert_eq!(gate.active_turns(), 1);
            assert!(gate.is_busy(0));
            let _g2 = gate.enter();
            assert_eq!(gate.active_turns(), 2);
        }
        assert_eq!(gate.active_turns(), 0);
        assert!(!gate.is_busy(0));
        assert!(gate.is_busy(5));

        // Task abort releases guard via Drop.
        let gate_clone = Arc::clone(&gate);
        let handle = tokio::spawn(async move {
            let _guard = gate_clone.enter();
            std::future::pending::<()>().await;
        });
        tokio::task::yield_now().await;
        assert_eq!(gate.active_turns(), 1);
        handle.abort();
        assert!(handle.await.unwrap_err().is_cancelled());
        assert_eq!(gate.active_turns(), 0);

        // Panic releases guard via Drop.
        let gate_panic = Arc::clone(&gate);
        let join = tokio::spawn(async move {
            let _guard = gate_panic.enter();
            panic!("simulated human turn panic");
        })
        .await;
        assert!(join.unwrap_err().is_panic());
        assert_eq!(gate.active_turns(), 0);
    }

    #[tokio::test]
    async fn human_turn_scope_deduplicates_nested_calls_and_ignores_autonomous_context() {
        let home = tempfile::tempdir().unwrap();
        let gate = gate_for_home(home.path());

        // Nested human_turn_scope increments only once.
        human_turn_scope(home.path(), async {
            assert_eq!(gate.active_turns(), 1);
            human_turn_scope(home.path(), async {
                assert_eq!(gate.active_turns(), 1);
            })
            .await;
            assert_eq!(gate.active_turns(), 1);
        })
        .await;
        assert_eq!(gate.active_turns(), 0);

        // Autonomous context suppresses counting completely.
        crate::autonomous_runtime::scope(home.path(), "worker", &[], async {
            assert!(crate::autonomous_runtime::is_autonomous_context());
            human_turn_scope(home.path(), async {
                assert_eq!(gate.active_turns(), 0);
            })
            .await;
        })
        .await;
        assert_eq!(gate.active_turns(), 0);

        // Conditional false (bot or anonymous guest) does not increment.
        human_turn_scope_if(home.path(), false, async {
            assert_eq!(gate.active_turns(), 0);
        })
        .await;
    }

    #[tokio::test]
    async fn lost_wakeup_free_notified_wakes_immediately_on_last_turn_drop() {
        let gate = Arc::new(InteractiveActivityGate::new());
        let guard = gate.enter();

        // Pin and enable BEFORE checking is_busy (spec B.3.4 pattern).
        let notified = gate.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        assert!(gate.is_busy(0));

        // Drop guard before awaiting notified: because enable() ran first,
        // the wakeup is already buffered and awaiting completes immediately.
        drop(guard);
        tokio::time::timeout(std::time::Duration::from_millis(200), notified)
            .await
            .expect("notified must not miss wakeup");
        assert!(!gate.is_busy(0));
    }

    #[test]
    fn cooldown_math_handles_zero_active_and_elapsed_windows() {
        let gate = Arc::new(InteractiveActivityGate::new());
        assert_eq!(gate.cooldown_remaining_ms(10_000, 5), Some(0));
        assert!(!gate.is_busy_at(10_000, 5));

        gate.last_idle_unix_ms.store(10_000, Ordering::Release);
        assert!(gate.is_busy_at(12_000, 5));
        assert_eq!(gate.cooldown_remaining_ms(12_000, 5), Some(3_000));
        assert!(!gate.is_busy_at(15_000, 5));
        assert_eq!(gate.cooldown_remaining_ms(15_000, 5), Some(0));
        assert!(!gate.is_busy_at(12_000, 0));
    }
}
