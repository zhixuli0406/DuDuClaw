//! Standing-send-only cross-process lease; never an approvals.db write lock.
//!
//! A single global file avoids enumerating grants while policy/employee/source
//! invalidation can affect many grants or race issuance. All participants use
//! this fixed name (no untrusted grant ID enters a path). Only standing sends
//! serialize; unrelated approval writers never take this lease.
use std::{io, path::Path, time::Duration};
use crate::fs_lock::{FileLockGuard, lock_exclusive_within};

pub const WAIT: Duration = Duration::from_secs(20);

pub fn acquire(home: &Path, wait: Duration) -> io::Result<FileLockGuard> {
    // The helper appends .lock. Never unlink it: waiters must share one inode.
    lock_exclusive_within(&home.join("locks/standing_send"), wait.min(WAIT))
}

/// Revocation must persist even if the lease times out or cannot be opened.
/// A holder may already have passed its final check/submitted its POST; that
/// send cannot be recalled. Commit the revocation before returning/publishing
/// the change so every later sender fails its final DB/journal recheck.
pub fn for_revocation(home: &Path, wait: Duration) -> Option<FileLockGuard> {
    match acquire(home, wait) {
        Ok(lease) => Some(lease),
        Err(error) => {
            if !wait.is_zero() || error.kind() != io::ErrorKind::TimedOut {
                tracing::warn!(%error, "standing lease unavailable; persisting revocation without waiting further");
            }
            None
        }
    }
}
