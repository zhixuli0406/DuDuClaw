//! Native pipe-spawn provenance. No constructor accepts diagnostic text.
use std::{cell::RefCell, future::Future, io};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnResourceExhausted {
    code: i32,
    message: String,
}

impl SpawnResourceExhausted {
    pub fn code(&self) -> i32 { self.code }
    pub fn message(&self) -> &str { &self.message }
}

tokio::task_local! {
    static SPAWN_FAILURE: RefCell<Option<SpawnResourceExhausted>>;
}

/// Scope only the native backend launch, not output collection or provider I/O.
pub fn capture<F: Future>(future: F)
    -> impl Future<Output = (F::Output, Option<SpawnResourceExhausted>)>
{
    // Box before returning so even the unpolled capture never embeds F inline.
    let future = Box::pin(future);
    Box::pin(SPAWN_FAILURE.scope(RefCell::new(None), async move {
        let result = future.await;
        let failure = SPAWN_FAILURE.with(|slot| slot.borrow_mut().take());
        (result, failure)
    }))
}

/// Called only with the result of our own Command::spawn, before any binding
/// or pipe handling. Keep the original io::Error intact for existing callers.
pub(crate) fn native_spawn<T>(result: io::Result<T>) -> io::Result<T> {
    #[cfg(unix)]
    let failure = result.as_ref().err().and_then(|error| {
        let code = error.raw_os_error()?;
        matches!(code, libc::EAGAIN | libc::ENOMEM).then(|| SpawnResourceExhausted {
            code, message: error.to_string(),
        })
    });
    #[cfg(not(unix))]
    let failure = None;
    let _ = SPAWN_FAILURE.try_with(|slot| *slot.borrow_mut() = failure);
    result
}
