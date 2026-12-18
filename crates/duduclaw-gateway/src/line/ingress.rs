//! LINE durable-inbox adapter: acceptance snapshot, workers, delivery.
//!
//! - [`revision`]: the route/authority snapshot of one event.
//! - [`worker`]: the bounded workers.
//! - [`upkeep`]: the snapshot lane and the maintenance task.
//! - [`delivery`]: reply / late-reply Push / progress / document notices.

pub(super) async fn stamped_route(
    state: &super::LineState,
    event: &super::LineEvent,
    payload: &serde_json::Value,
) -> Result<Option<crate::channel_routes::InboundRoute>, ()> {
    if super::line_decision_fastlane(event) || matches!(event.event_type.as_str(), "follow" | "unfollow") {
        return Ok(None);
    }
    let revision = payload.get("route_revision").and_then(serde_json::Value::as_str).ok_or(())?;
    let destination = payload.get("destination").and_then(serde_json::Value::as_str).ok_or(())?;
    let session = format!("line:{}", line_conversation(event));
    crate::channel_routes::admit(&state.ctx, "line", destination, &session, super::trigger::sender_of(event))
        .await.filter(|route| route.stamp() == revision)
        .map(|route| Some(route.with_provider_event(event.webhook_event_id.clone())))
        .ok_or(())
}
use super::*;

mod delivery;
mod merge;
mod revision;
mod upkeep;
mod worker;

pub(super) use delivery::{
    LineNoticeCollector, deliver, deliver_with_reply_extra, line_progress_callback, QUOTE_RECEIPT,
};
#[cfg(test)]
use revision::line_revision;
pub(super) use upkeep::spawn_snapshots;
pub(super) use worker::drain_line_ingress;
#[cfg(test)]
use worker::{IngressLane, drain_line_worker};

/// What a send needs to revalidate: the store, the event, and the snapshot
/// the run was admitted under.
#[derive(Clone)]
pub(crate) struct Binding {
    pub state: LineState,
    pub revision: String,
    pub authorization: String,
    pub payload: serde_json::Value,
    pub row: crate::channel_ingress::IngressRow,
}

// A run's receipt is scoped to one accepted event; it never stores provider
// text or tokens.
tokio::task_local! {
    pub(super) static RUN: std::cell::RefCell<delivery::RunReceipt>;
    static PROGRESS: Arc<delivery::ProgressLedger>;
    pub(super) static INGRESS_BINDING: Binding;
}

/// Record why the run's answer did not go out. The most serious reason wins
/// (a possibly-delivered outcome is never downgraded; review I-LOW-2).
pub(super) fn record_reply_failure(reason: &'static str) {
    let _ = RUN.try_with(|r| {
        let mut r = r.borrow_mut();
        let keep = r
            .outcome
            .is_some_and(|old| delivery::is_uncertain(old) && !delivery::is_uncertain(reason));
        if !keep {
            r.outcome = Some(reason);
        }
    });
}

/// The stop switch (`[channel_ingress] line_enabled`, default on).
pub(crate) async fn durable_line_enabled(home: &Path) -> bool {
    crate::channel_ingress::config::IngressConfig::load(home)
        .await
        .line_enabled
}

pub(super) fn line_conversation(event: &LineEvent) -> String {
    let source = event.source.as_ref();
    source
        .and_then(|s| {
            s.group_id
                .as_deref()
                .or(s.room_id.as_deref())
                .or(s.user_id.as_deref())
        })
        .unwrap_or("unknown")
        .to_string()
}

pub(super) fn claim_worker_home(state: &LineState) -> bool {
    static HOMES: std::sync::OnceLock<
        std::sync::Mutex<
            std::collections::HashMap<
                PathBuf,
                std::sync::Weak<crate::channel_ingress::IngressStore>,
            >,
        >,
    > = std::sync::OnceLock::new();
    let Some(store) = &state.ingress else {
        return false;
    };
    let Ok(mut homes) = HOMES.get_or_init(Default::default).lock() else {
        return false;
    };
    // Review L14a: the same key the store uses, so two spellings of one
    // home do not start two worker sets.
    let key = std::fs::canonicalize(&state.home_dir).unwrap_or_else(|_| state.home_dir.clone());
    if homes.get(&key).and_then(std::sync::Weak::upgrade).is_some() {
        return false;
    }
    homes.insert(key, Arc::downgrade(store));
    true
}

/// Upper bound for LINE ingress tests that poll until the worker reaches a
/// state. Generous on purpose: each wait ends as soon as the state is
/// reached, and a loaded Windows CI runner (8,000+ gateway tests at once)
/// has missed the old 5 s bound (2026-10-12, run 38209169522).
#[cfg(test)]
pub(crate) const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(30);
#[cfg(test)]
mod durable_ingress_tests;
#[cfg(test)]
mod f2_tests;
#[cfg(test)]
mod f5_tests;
#[cfg(test)]
mod merge_e2e_tests;
#[cfg(test)]
mod native_fastlane_tests;

#[cfg(test)]
type DispatchTestHook = (Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>);
#[cfg(test)]
#[derive(Default)]
struct WorkerTestProbe {
    starts: std::sync::atomic::AtomicUsize,
    renewals: std::sync::Mutex<std::collections::HashMap<String, usize>>,
    panic_events: std::sync::Mutex<std::collections::HashSet<String>>,
}
#[cfg(test)]
fn worker_test_probes()
-> &'static std::sync::Mutex<std::collections::HashMap<PathBuf, Arc<WorkerTestProbe>>> {
    static PROBES: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<PathBuf, Arc<WorkerTestProbe>>>,
    > = std::sync::OnceLock::new();
    PROBES.get_or_init(Default::default)
}
#[cfg(test)]
fn worker_test_probe(home: &Path) -> Option<Arc<WorkerTestProbe>> {
    worker_test_probes().lock().unwrap().get(home).cloned()
}
#[cfg(test)]
fn dispatch_test_hooks()
-> &'static std::sync::Mutex<std::collections::HashMap<(PathBuf, String), DispatchTestHook>> {
    static HOOKS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<(PathBuf, String), DispatchTestHook>>,
    > = std::sync::OnceLock::new();
    HOOKS.get_or_init(Default::default)
}
#[cfg(test)]
async fn dispatch_test_pause(state: &LineState, row: &crate::channel_ingress::IngressRow) {
    let hook = dispatch_test_hooks()
        .lock()
        .unwrap()
        .get(&(state.home_dir.clone(), row.event_id.clone()))
        .cloned();
    if let Some((entered, release)) = hook {
        entered.notify_one();
        release.notified().await;
    }
    if worker_test_probe(&state.home_dir)
        .is_some_and(|p| p.panic_events.lock().unwrap().remove(&row.event_id))
    {
        panic!("injected dispatch panic");
    }
}

#[cfg(test)]
pub(super) async fn decision_commit_test_pause(state: &LineState, event_id: &str) {
    let hook = dispatch_test_hooks()
        .lock()
        .unwrap()
        .get(&(state.home_dir.clone(), format!("decision-after-{event_id}")))
        .cloned();
    if let Some((entered, release)) = hook {
        entered.notify_one();
        release.notified().await;
    }
}

/// Called by the shared reply path after channel access gates and injection
/// checks, never merely because an ingress snapshot selected an employee.
pub(crate) async fn attach_credential_holder(home: &Path, agent: &str) {
    let Ok(ids) = INGRESS_BINDING.try_with(|binding| {
        let mut ids = vec![binding.row.id.clone()];
        if let Some(merged) = binding.payload.get("merged").and_then(serde_json::Value::as_array) {
            ids.extend(merged.iter().filter_map(|m| m["id"].as_str().map(str::to_owned)));
        }
        ids
    }) else { return };
    for id in ids {
        if crate::credential_ledger::attach_ingress_holder(home, &format!("line-ingress:{id}"), agent).await.is_err() {
            warn!("LINE credential holder registration unavailable");
        }
    }
}
