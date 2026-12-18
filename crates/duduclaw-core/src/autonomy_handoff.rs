//! Host-installed admission at transport boundaries, once per outbound call.
//! Model calls additionally require explicit employee or host authority.
use crate::autonomy_gate::AdmissionGuard;
use std::{future::Future, pin::Pin, sync::Arc};

pub type AdmissionFuture =
    Pin<Box<dyn Future<Output = Result<Option<AdmissionGuard>, String>> + Send>>;

#[derive(Clone)]
struct Hooks {
    admit: Arc<dyn Fn() -> AdmissionFuture + Send + Sync>,
    handed_off: Arc<dyn Fn() + Send + Sync>,
}

pub type ModelCheckFuture = Pin<Box<dyn Future<Output = Result<(), String>> + Send>>;
type ModelCheck = Arc<dyn Fn() -> ModelCheckFuture + Send + Sync>;

tokio::task_local! {
    static HOOKS: Hooks;
    static FOREGROUND_MODEL_CHECKS: Vec<ModelCheck>;
}

/// Add a live foreground model check without replacing autonomous admission.
pub fn scope_foreground_model_check<F: Future>(
    check: impl Fn() -> ModelCheckFuture + Send + Sync + 'static,
    future: F,
) -> impl Future<Output = F::Output> {
    let mut checks = FOREGROUND_MODEL_CHECKS.try_with(Clone::clone).unwrap_or_default();
    checks.push(Arc::new(check));
    FOREGROUND_MODEL_CHECKS.scope(checks, Box::pin(future))
}

pub async fn check_foreground_model() -> Result<(), String> {
    let checks = FOREGROUND_MODEL_CHECKS.try_with(Clone::clone).unwrap_or_default();
    for check in checks {
        check().await?;
    }
    Ok(())
}

pub fn scope<F: Future>(
    admit: fn() -> AdmissionFuture,
    handed_off: fn(),
    future: F,
) -> impl Future<Output = F::Output> {
    scope_owned(admit, handed_off, future)
}

/// Owned hooks let hosts capture identity instead of relying on task-locals in
/// detached transports. The callbacks must retain the initiating authority.
pub fn scope_owned<F: Future>(
    admit: impl Fn() -> AdmissionFuture + Send + Sync + 'static,
    handed_off: impl Fn() + Send + Sync + 'static,
    future: F,
) -> impl Future<Output = F::Output> {
    // Keep the transport future out of every enclosing task-local frame.
    // Boxing inside an async fn would still embed F in its initial state.
    HOOKS.scope(
        Hooks {
            admit: Arc::new(admit),
            handed_off: Arc::new(handed_off),
        },
        Box::pin(future),
    )
}

#[derive(Clone)]
pub struct CapturedScope {
    hooks: Option<Hooks>,
    tier: Option<crate::model_handoff::Check>,
    foreground: Option<Vec<ModelCheck>>,
}

pub fn capture() -> Option<CapturedScope> {
    let hooks = HOOKS.try_with(Clone::clone).ok();
    let tier = crate::model_handoff::capture();
    let foreground = FOREGROUND_MODEL_CHECKS.try_with(Clone::clone).ok();
    if hooks.is_none() && tier.is_none() && foreground.is_none() {
        None
    } else {
        Some(CapturedScope { hooks, tier, foreground })
    }
}

pub fn restore<F: Future>(
    scope: Option<CapturedScope>,
    future: F,
) -> impl Future<Output = F::Output> {
    let future = Box::pin(future);
    async move {
        match scope {
            Some(scope) => crate::model_handoff::restore(scope.tier, async move {
                let invocation = async move {
                    match scope.hooks {
                        Some(hooks) => HOOKS.scope(hooks, future).await,
                        None => future.await,
                    }
                };
                match scope.foreground {
                    Some(checks) => FOREGROUND_MODEL_CHECKS.scope(checks, invocation).await,
                    None => invocation.await,
                }
            }).await,
            None => future.await,
        }
    }
}

/// Autonomy-only lease for generic process work. Acquire immediately before
/// send/spawn, never around a tool loop. Model HTTP transports must use admit().
pub async fn admit_autonomy() -> Result<AutonomyHandoffGuard, String> {
    let hooks = HOOKS.try_with(Clone::clone).ok();
    let admission = match &hooks {
        Some(hooks) => (hooks.admit)().await?,
        None => None,
    };
    duduclaw_execution::model_handoff::revalidate_inherited_model()?;
    Ok(AutonomyHandoffGuard {
        admission,
        hooks,
        request_started: false,
    })
}

/// Autonomy lease for non-model work. Cannot be passed to a provider HTTP sink.
pub struct AutonomyHandoffGuard {
    admission: Option<AdmissionGuard>,
    hooks: Option<Hooks>,
    request_started: bool,
}

/// A model handoff always owns explicit authority, even after leaving its scope.
pub struct HandoffGuard {
    tier: crate::model_handoff::Check,
    autonomy: AutonomyHandoffGuard,
}

pub async fn admit() -> Result<HandoffGuard, String> {
    let autonomy = admit_autonomy().await?;
    check_foreground_model().await?;
    crate::model_handoff::revalidate()?;
    let tier = crate::model_handoff::capture().ok_or("model_call_scope_missing")?;
    Ok(HandoffGuard { tier, autonomy })
}

impl HandoffGuard {
    pub fn revalidate_model(&self) -> Result<(), String> { self.tier.revalidate() }
    pub fn request_started(&mut self) { self.autonomy.request_started(); }
    pub fn handed_off(self) { self.autonomy.handed_off(); }
}

impl AutonomyHandoffGuard {
    /// A failed/cancelled HTTP send may already have reached the server. Keep
    /// the lease until send ends, but never later replay it as an unstarted turn.
    pub fn request_started(&mut self) {
        self.request_started = true;
    }

    /// Call after successful spawn or response headers, before waiting/reading.
    /// On failure/cancellation normal drop also releases the admission lease.
    pub fn handed_off(mut self) {
        if let Some(hooks) = &self.hooks {
            (hooks.handed_off)();
        }
        self.request_started = false;
        drop(self.admission.take());
    }
}

impl Drop for AutonomyHandoffGuard {
    fn drop(&mut self) {
        if self.request_started
            && let Some(hooks) = &self.hooks
        {
            (hooks.handed_off)();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn large_future() {
        let payload = [0u8; 64 * 1024];
        std::future::pending::<()>().await;
        std::hint::black_box(payload);
    }

    #[tokio::test]
    async fn foreground_model_check_survives_nested_and_captured_scopes() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let live = Arc::new(AtomicBool::new(true));
        let guard = live.clone();
        let snapshot = scope_foreground_model_check(
            move || {
                let guard = guard.clone();
                Box::pin(async move {
                    if guard.load(Ordering::SeqCst) { Ok(()) } else { Err("route revoked".into()) }
                })
            },
            async {
                scope_foreground_model_check(
                    || Box::pin(async { Ok(()) }),
                    async {
                        check_foreground_model().await.unwrap();
                        capture().unwrap()
                    },
                ).await
            },
        ).await;
        live.store(false, Ordering::SeqCst);
        check_foreground_model().await.unwrap();
        let result = tokio::spawn(restore(Some(snapshot), check_foreground_model()))
            .await.unwrap();
        assert_eq!(result, Err("route revoked".into()));
    }

    #[test]
    fn autonomy_scopes_bound_transport_future_size() {
        fn admission() -> AdmissionFuture {
            Box::pin(async { Ok(None) })
        }
        fn assert_small(future: impl Future<Output = ()>) {
            assert!(std::mem::size_of_val(&future) < 4096);
        }
        assert!(std::mem::size_of_val(&large_future()) >= 64 * 1024);
        assert_small(scope(admission, || {}, large_future()));
        assert_small(scope_owned(admission, || {}, large_future()));
        assert_small(restore(None, large_future()));
    }
}
