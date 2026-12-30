//! Runtime-resizable concurrency gate for scheduled and manual cron executions.
//!
//! Replaces the historical fixed `Semaphore::new(4)` with an atomic-safe gate
//! supporting runtime `max_concurrent` updates (`1..=64`), interactive-mode
//! sub-limits (`try_acquire_under`), non-blocking manual admission, and RAII
//! slot release on drop/panic/cancel.

use std::sync::{Arc, Mutex as StdMutex};

use tokio::sync::Notify;

use crate::cron_config::{MAX_MAX_CONCURRENT, MIN_MAX_CONCURRENT};

struct GateState {
    limit: usize,
    in_flight: usize,
    closed: bool,
}

/// Runtime-resizable cron execution concurrency gate.
pub struct DynamicConcurrencyGate {
    state: StdMutex<GateState>,
    notify: Notify,
}

/// RAII guard holding one cron execution slot. Dropping releases the slot and
/// wakes waiting dispatchers.
pub struct SlotGuard {
    gate: Arc<DynamicConcurrencyGate>,
    notify_on_drop: bool,
}

impl SlotGuard {
    /// No execution started, so this dispatcher must not wake itself up.
    pub(super) fn release_unclaimed(mut self) {
        self.notify_on_drop = false;
    }
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        {
            let mut state = self.gate.state.lock().unwrap_or_else(|e| e.into_inner());
            state.in_flight = state.in_flight.saturating_sub(1);
        }
        if self.notify_on_drop {
            self.gate.notify.notify_waiters();
        }
    }
}

impl DynamicConcurrencyGate {
    /// Construct a new gate with `limit` clamped to `MIN_MAX_CONCURRENT..=MAX_MAX_CONCURRENT`.
    pub fn new(limit: usize) -> Self {
        Self {
            state: StdMutex::new(GateState {
                limit: limit.clamp(MIN_MAX_CONCURRENT, MAX_MAX_CONCURRENT),
                in_flight: 0,
                closed: false,
            }),
            notify: Notify::new(),
        }
    }

    /// Current configured concurrency ceiling.
    pub fn limit(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).limit
    }

    /// Number of currently executing runs holding a slot.
    pub fn in_flight(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .in_flight
    }

    /// Number of free slots remaining under the current limit.
    pub fn available(&self) -> usize {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            0
        } else {
            state.limit.saturating_sub(state.in_flight)
        }
    }

    /// Dynamically adjust the concurrency ceiling at runtime (`1..=64`).
    /// In-flight runs are never killed; lowering the limit prevents new starts
    /// until `in_flight` drops below the new ceiling, while raising it wakes
    /// waiting dispatchers immediately.
    pub fn set_limit(&self, new_limit: usize) {
        let clamped = new_limit.clamp(MIN_MAX_CONCURRENT, MAX_MAX_CONCURRENT);
        let grew = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let prev = state.limit;
            state.limit = clamped;
            clamped > prev
        };
        if grew {
            self.notify.notify_waiters();
        }
    }

    /// Non-blocking attempt to acquire one execution slot under the current limit.
    pub fn try_acquire(self: &Arc<Self>) -> Option<SlotGuard> {
        self.try_acquire_under(usize::MAX)
    }

    /// Non-blocking attempt to acquire one execution slot under
    /// `min(self.limit, effective_limit)` (used for `interactive_cron_concurrency`).
    pub fn try_acquire_under(self: &Arc<Self>, effective_limit: usize) -> Option<SlotGuard> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let cap = state.limit.min(effective_limit);
        if state.closed || state.in_flight >= cap {
            return None;
        }
        state.in_flight += 1;
        Some(SlotGuard {
            gate: Arc::clone(self),
            notify_on_drop: true,
        })
    }

    /// Close the gate so all future acquisitions fail closed.
    pub fn close(&self) {
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.closed = true;
        }
        self.notify.notify_waiters();
    }

    /// Future resolved whenever a slot is released or the limit is raised.
    /// Pin and call `enable()` before checking `try_acquire` for lost-wakeup-free waits.
    pub fn notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.notify.notified()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dynamic_limit_resizing_and_interactive_sublimit() {
        let gate = Arc::new(DynamicConcurrencyGate::new(2));
        assert_eq!(gate.limit(), 2);
        assert_eq!(gate.available(), 2);

        let s1 = gate.try_acquire().unwrap();
        let s2 = gate.try_acquire().unwrap();
        assert!(gate.try_acquire().is_none());
        assert_eq!(gate.in_flight(), 2);
        assert_eq!(gate.available(), 0);

        // Raising limit immediately frees a new slot.
        gate.set_limit(4);
        assert_eq!(gate.available(), 2);
        let s3 = gate.try_acquire().unwrap();
        assert_eq!(gate.in_flight(), 3);

        // Lowering below in_flight does not panic or kill active runs; blocks new starts.
        gate.set_limit(1);
        assert!(gate.try_acquire().is_none());
        assert_eq!(gate.available(), 0);

        drop((s1, s2, s3));
        assert_eq!(gate.in_flight(), 0);
        assert_eq!(gate.available(), 1);

        // Interactive sub-limit of 0 blocks even when limit >= 1.
        assert!(gate.try_acquire_under(0).is_none());
        let s4 = gate.try_acquire_under(1).unwrap();
        assert!(gate.try_acquire_under(1).is_none());
        drop(s4);

        gate.close();
        assert!(gate.try_acquire().is_none());
        assert_eq!(gate.available(), 0);
    }
}
