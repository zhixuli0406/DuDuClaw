//! Host-owned model authorization, checked at the final transport boundary.
//! This module carries a callback only; tier policy remains in the gateway.
use std::{future::Future, sync::Arc};
pub type Check = Arc<dyn Fn() -> Result<(), String> + Send + Sync>;
tokio::task_local! { static CHECK: Check; }
pub fn capture() -> Option<Check> { CHECK.try_with(Clone::clone).ok() }
pub fn revalidate() -> Result<(), String> {
    CHECK.try_with(|check| check()).unwrap_or(Ok(()))
}
pub fn scope<F: Future>(check: Check, future: F) -> impl Future<Output = F::Output> {
    let outer = capture();
    let combined: Check = Arc::new(move || {
        if let Some(outer) = &outer { outer()?; }
        check()
    });
    CHECK.scope(combined, Box::pin(future))
}
pub fn restore<F: Future>(check: Option<Check>, future: F) -> impl Future<Output = F::Output> {
    let future = Box::pin(future);
    async move { match check { Some(check) => scope(check, future).await, None => future.await } }
}
