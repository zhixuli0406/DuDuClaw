//! Explicit host-owned model authority at the final transport boundary.
use std::{future::Future, sync::Arc};
type Revalidate = Arc<dyn Fn() -> Result<(), String> + Send + Sync>;

/// Sealed host authority. No Default, deserialization, or safe public constructor.
/// This is distinct from an employee's retained TierPermit.
#[derive(Clone)]
pub struct HostCallPermit { check: Revalidate }

impl HostCallPermit {
    /// Cross-crate host boundary; never call this from a provider or fallback.
    ///
    /// # Safety
    /// The caller must establish a human/employee-less utility operation from
    /// trusted host state, retaining all parent checks. Absence of a task-local
    /// is NOT evidence. Production mint sites are pinned by gateway parity tests.
    pub unsafe fn at_trusted_host_boundary(check: Revalidate) -> Self { Self { check } }

    pub fn scope<F: Future>(self, future: F) -> impl Future<Output = F::Output> {
        scope(Check(Authority::Host(self)), future)
    }
}

#[derive(Clone)]
enum Authority { Employee(Revalidate), Host(HostCallPermit), Both(Box<Check>, Box<Check>) }

/// Opaque, non-optional model capability; only trusted host boundaries mint it.
#[derive(Clone)]
pub struct Check(Authority);
impl Check {
    /// # Safety
    /// `check` must retain a gateway TierPermit for the selected employee/model.
    /// Providers and employee-controlled code must never manufacture authority.
    pub unsafe fn from_tier_permit(check: Revalidate) -> Self { Self(Authority::Employee(check)) }

    pub fn revalidate(&self) -> Result<(), String> {
        match &self.0 {
            Authority::Employee(check) => check(),
            Authority::Host(permit) => (permit.check)(),
            Authority::Both(outer, inner) => { outer.revalidate()?; inner.revalidate() },
        }
    }
}

tokio::task_local! { static CHECK: Check; }
pub fn capture() -> Option<Check> { CHECK.try_with(Clone::clone).ok() }
pub fn revalidate() -> Result<(), String> {
    capture().ok_or_else(|| "model_call_scope_missing".to_owned())?.revalidate()
}

/// General process tools also use this backend. This only rechecks inherited
/// authority; it never grants model admission. Model entry points must use
/// revalidate() and the provider's typed sink.
pub fn revalidate_inherited_model() -> Result<(), String> {
    match capture() { Some(check) => check.revalidate(), None => Ok(()) }
}

pub fn scope<F: Future>(check: Check, future: F) -> impl Future<Output = F::Output> {
    let combined = match capture() {
        Some(outer) => Check(Authority::Both(Box::new(outer), Box::new(check))),
        None => check,
    };
    CHECK.scope(combined, Box::pin(future))
}
pub fn restore<F: Future>(check: Option<Check>, future: F) -> impl Future<Output = F::Output> {
    let future = Box::pin(future);
    async move { match check { Some(check) => scope(check, future).await, None => future.await } }
}
