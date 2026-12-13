//! Termination stays masked in PID 1 until it drops the last runtime handles.
//! Checking only a signal-handler flag would miss cancellation during delivery.
pub(super) fn pending() -> bool {
    // SAFETY: sigpending initializes the supplied sigset_t on success. The mask
    // remains blocked throughout this check. No other process is signalled.
    unsafe {
        let mut pending: libc::sigset_t = std::mem::zeroed();
        if libc::sigpending(&mut pending) != 0 {
            return true;
        }
        [libc::SIGTERM, libc::SIGINT, libc::SIGHUP]
            .into_iter()
            .any(|signal| libc::sigismember(&pending, signal) != 0)
    }
}
